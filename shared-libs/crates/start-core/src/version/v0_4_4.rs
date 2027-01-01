use exver::VersionRange;
use imbl_value::json;

use super::v0_3_5::V0_3_0_COMPAT;
use super::{VersionT, v0_4_3_1};
use crate::prelude::*;

lazy_static::lazy_static! {
    static ref V0_4_4: exver::Version = exver::Version::new([0, 4, 4], []);
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Version;

impl VersionT for Version {
    type Previous = v0_4_3_1::Version;
    type PreUpRes = ();

    async fn pre_up(self) -> Result<Self::PreUpRes, Error> {
        Ok(())
    }
    fn semver(self) -> exver::Version {
        V0_4_4.clone()
    }
    fn compat(self) -> &'static VersionRange {
        &V0_3_0_COMPAT
    }
    fn up(self, db: &mut Value, _: Self::PreUpRes) -> Result<Value, Error> {
        move_system_smtp_to_table(db)?;
        Ok(Value::Null)
    }
    fn down(self, db: &mut Value) -> Result<(), Error> {
        restore_system_smtp(db)
    }
}

/// Turns the server-wide SMTP setting into a table entry, its password kept privately.
/// Refreshes the entry a rollback left behind instead of adding another.
fn move_system_smtp_to_table(db: &mut Value) -> Result<(), Error> {
    let Some(smtp) = db
        .get_mut("public")
        .and_then(|public| public.get_mut("serverInfo"))
        .and_then(Value::as_object_mut)
        .and_then(|info| info.remove("smtp"))
    else {
        return Ok(());
    };
    if smtp.is_null() {
        if let Some(private) = db.get_mut("private").and_then(Value::as_object_mut) {
            private.remove("legacySmtpServer");
            private.remove("legacySmtpFrom");
        }
        return Ok(());
    }
    let id = db["private"]["legacySmtpServer"]
        .as_str()
        .filter(|id| !db["public"]["smtpServers"][*id].is_null())
        .map(InternedString::from)
        .unwrap_or_else(|| InternedString::from(crate::smtp::SmtpServerId::new().to_string()));
    let host = smtp["host"].clone();
    let connection = json!({
        "host": host,
        "port": smtp["port"],
        "security": smtp.get("security").cloned().unwrap_or_else(|| json!("starttls")),
        "username": smtp["username"],
    });
    let servers = db
        .get_mut("public")
        .and_then(Value::as_object_mut)
        .or_not_found("public")?
        .entry("smtpServers".into())
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .or_not_found("smtpServers")?;
    if !servers.contains_key(&id) {
        let name = crate::smtp::first_free_name(
            host.as_str().unwrap_or_default().to_owned(),
            servers
                .values()
                .filter_map(|server| server["name"].as_str()),
        );
        servers.insert(id.clone(), json!({ "name": name, "assignments": {} }));
    }
    let server = servers.get_mut(&id).or_not_found("smtpServers")?;
    let server = server.as_object_mut().or_not_found("smtpServers")?;
    for (key, value) in connection.as_object().into_iter().flatten() {
        server.insert(key.clone(), value.clone());
    }
    let private = db
        .get_mut("private")
        .and_then(Value::as_object_mut)
        .or_not_found("private")?;
    private
        .entry("smtpCredentials".into())
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .or_not_found("smtpCredentials")?
        .insert(
            id.clone(),
            json!({ "password": smtp.get("password").cloned().unwrap_or(Value::Null) }),
        );
    private.insert("legacySmtpServer".into(), json!(&*id));
    private.insert("legacySmtpFrom".into(), smtp["from"].clone());
    Ok(())
}

/// Restores the server-wide SMTP setting from the entry it became; the table stays.
fn restore_system_smtp(db: &mut Value) -> Result<(), Error> {
    let Some(id) = db["private"]["legacySmtpServer"].as_str() else {
        return Ok(());
    };
    let server = &db["public"]["smtpServers"][id];
    if server.is_null() {
        return Ok(());
    }
    let smtp = json!({
        "host": server["host"],
        "port": server["port"],
        "from": db["private"]["legacySmtpFrom"],
        "username": server["username"],
        "password": db["private"]["smtpCredentials"][id]["password"],
        "security": server["security"],
    });
    db.get_mut("public")
        .and_then(|public| public.get_mut("serverInfo"))
        .and_then(Value::as_object_mut)
        .or_not_found("serverInfo")?
        .insert("smtp".into(), smtp);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_system_smtp_setting_becomes_a_private_table_entry() {
        let mut db = json!({
            "public": { "serverInfo": { "smtp": {
                "host": "smtp.example.com",
                "port": 587,
                "from": "Server <server@example.com>",
                "username": "server",
                "password": "secret",
                "security": "starttls",
            } } },
            "private": {},
        });
        move_system_smtp_to_table(&mut db).unwrap();
        assert!(db["public"]["serverInfo"].get("smtp").is_none());
        let servers = db["public"]["smtpServers"].as_object().unwrap();
        assert_eq!(servers.len(), 1);
        let (id, server) = servers.iter().next().unwrap();
        assert_eq!(server["name"], json!("smtp.example.com"));
        assert!(server.get("from").is_none());
        assert_eq!(
            db["private"]["legacySmtpFrom"],
            json!("Server <server@example.com>")
        );
        assert!(server.get("password").is_none());
        assert_eq!(
            db["private"]["smtpCredentials"][&**id]["password"],
            json!("secret")
        );
        assert_eq!(db["private"]["legacySmtpServer"], json!(&**id));

        let migrated = db.clone();
        move_system_smtp_to_table(&mut db).unwrap();
        assert_eq!(db, migrated);
    }

    #[test]
    fn the_migrated_server_takes_a_free_label() {
        let mut db = json!({
            "public": {
                "serverInfo": { "smtp": {
                    "host": "smtp.example.com",
                    "port": 587,
                    "from": "server@example.com",
                    "username": "server",
                    "password": null,
                } },
                "smtpServers": { "EXISTING": { "name": "SMTP.example.com", "assignments": {} } },
            },
            "private": {},
        });
        move_system_smtp_to_table(&mut db).unwrap();
        let id = db["private"]["legacySmtpServer"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            db["public"]["smtpServers"][&*id]["name"],
            json!("smtp.example.com (2)")
        );
    }

    #[test]
    fn a_rollback_restores_the_system_smtp_setting_and_reupgrading_reuses_its_entry() {
        let setting = json!({
            "host": "smtp.example.com",
            "port": 587,
            "from": "Server <server@example.com>",
            "username": "server",
            "password": "secret",
            "security": "starttls",
        });
        let mut db = json!({
            "public": { "serverInfo": { "smtp": setting.clone() } },
            "private": {},
        });
        move_system_smtp_to_table(&mut db).unwrap();
        let id = db["private"]["legacySmtpServer"]
            .as_str()
            .unwrap()
            .to_owned();
        db["public"]["smtpServers"][&*id]["name"] = json!("Work");
        db["public"]["smtpServers"][&*id]["assignments"] = json!({ "service": { "from": null } });

        restore_system_smtp(&mut db).unwrap();
        assert_eq!(db["public"]["serverInfo"]["smtp"], setting);

        db["public"]["serverInfo"]["smtp"]["port"] = json!(465);
        move_system_smtp_to_table(&mut db).unwrap();
        let servers = db["public"]["smtpServers"].as_object().unwrap();
        assert_eq!(servers.len(), 1);
        let server = &servers[&*id];
        assert_eq!(server["port"], json!(465));
        assert_eq!(server["name"], json!("Work"));
        assert_eq!(
            server["assignments"],
            json!({ "service": { "from": null } })
        );
        assert_eq!(db["private"]["legacySmtpServer"], json!(id));

        restore_system_smtp(&mut db).unwrap();
        db["public"]["serverInfo"]["smtp"] = Value::Null;
        move_system_smtp_to_table(&mut db).unwrap();
        assert!(db["private"]["legacySmtpServer"].is_null());
        assert_eq!(
            db["public"]["smtpServers"][&*id]["assignments"],
            json!({ "service": { "from": null } })
        );
    }
}
