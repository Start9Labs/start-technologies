use std::collections::BTreeSet;

use crate::db::model::DatabaseModel;
use crate::service::effects::prelude::*;
use crate::status::health_check::NamedHealthCheckResult;
use crate::{HealthCheckId, PackageId};

#[derive(Debug, Clone, Serialize, Deserialize, visit_rs::VisitFields)]
#[serde(rename_all = "camelCase")]
pub struct SetHealth {
    id: HealthCheckId,
    #[serde(flatten)]
    result: NamedHealthCheckResult,
}

rpc_toolkit::reflect_ts!(SetHealth);
rpc_toolkit::ts_export!(SetHealth, namespaces = [""]);
pub async fn set_health(
    context: EffectContext,
    SetHealth { id, result }: SetHealth,
) -> Result<(), Error> {
    let context = context.deref()?;

    let package_id = &context.seed.id;
    context
        .seed
        .ctx
        .db
        .mutate(move |db| {
            db.as_public_mut()
                .as_package_data_mut()
                .as_idx_mut(package_id)
                .or_not_found(package_id)?
                .as_status_info_mut()
                .as_health_mut()
                .insert(&id, &result)
        })
        .await
        .result?;
    Ok(())
}

/// Health check results to remove from the calling package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, visit_rs::VisitFields, Parser)]
#[group(skip)]
#[serde(rename_all = "camelCase")]
pub struct ClearHealth {
    /// Health check IDs whose results are removed. IDs without a result are ignored.
    #[arg(help = "help.arg.health-check-ids")]
    pub ids: Vec<HealthCheckId>,
}

rpc_toolkit::reflect_ts!(ClearHealth);
rpc_toolkit::ts_export!(ClearHealth, namespaces = [""]);

fn apply_clear_health(
    db: &mut DatabaseModel,
    package_id: &PackageId,
    ClearHealth { ids }: ClearHealth,
) -> Result<(), Error> {
    let ids: BTreeSet<_> = ids.into_iter().collect();
    db.as_public_mut()
        .as_package_data_mut()
        .as_idx_mut(package_id)
        .or_not_found(package_id)?
        .as_status_info_mut()
        .as_health_mut()
        .mutate(|health| Ok(health.retain(|id, _| !ids.contains(id))))
}

pub async fn clear_health(context: EffectContext, params: ClearHealth) -> Result<(), Error> {
    let context = context.deref()?;
    if params.ids.is_empty() {
        return Ok(());
    }
    let package_id = &context.seed.id;
    context
        .seed
        .ctx
        .db
        .mutate(move |db| apply_clear_health(db, package_id, params))
        .await
        .result?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use imbl_value::json;

    use super::*;

    fn health_db() -> DatabaseModel {
        DatabaseModel::from(json!({
            "public": {
                "packageData": {
                    "pkg": {
                        "statusInfo": {
                            "health": {
                                "worker-a": { "name": "Worker A", "result": "success", "message": null },
                                "worker-b": { "name": "Worker B", "result": "success", "message": null },
                                "worker-c": { "name": "Worker C", "result": "loading", "message": "syncing", "waiting": false },
                            },
                        },
                    },
                },
            },
        }))
    }

    fn health_ids(db: &DatabaseModel) -> Vec<String> {
        let pkg: PackageId = "pkg".parse().unwrap();
        db.as_public()
            .as_package_data()
            .as_idx(&pkg)
            .unwrap()
            .as_status_info()
            .as_health()
            .de()
            .unwrap()
            .keys()
            .map(|id| id.to_string())
            .collect()
    }

    fn clear(ids: &[&str]) -> ClearHealth {
        ClearHealth {
            ids: ids.iter().map(|id| id.parse().unwrap()).collect(),
        }
    }

    #[test]
    fn clear_health_removes_only_listed_ids() {
        let pkg: PackageId = "pkg".parse().unwrap();
        let mut db = health_db();

        apply_clear_health(&mut db, &pkg, clear(&["worker-b"])).unwrap();
        assert_eq!(health_ids(&db), vec!["worker-a", "worker-c"]);

        apply_clear_health(&mut db, &pkg, clear(&["absent"])).unwrap();
        assert_eq!(health_ids(&db), vec!["worker-a", "worker-c"]);

        apply_clear_health(&mut db, &pkg, clear(&[])).unwrap();
        assert_eq!(health_ids(&db), vec!["worker-a", "worker-c"]);

        apply_clear_health(&mut db, &pkg, clear(&["worker-a", "worker-c"])).unwrap();
        assert!(health_ids(&db).is_empty());
    }

    #[test]
    fn clear_health_wire_requires_ids_and_ignores_event_id() {
        let parsed: ClearHealth =
            serde_json::from_value(serde_json::json!({ "ids": ["worker-a"], "eventId": "evt-1" }))
                .unwrap();
        assert_eq!(parsed, clear(&["worker-a"]));
        assert!(serde_json::from_value::<ClearHealth>(serde_json::json!({})).is_err());
    }

    #[test]
    fn clear_health_cli_round_trips_wire() {
        let pkg: PackageId = "pkg".parse().unwrap();
        let parsed = ClearHealth::try_parse_from(["clear-health", "worker-a", "worker-b"]).unwrap();
        assert_eq!(parsed, clear(&["worker-a", "worker-b"]));

        let wire: ClearHealth =
            serde_json::from_value(serde_json::to_value(&parsed).unwrap()).unwrap();
        let mut db = health_db();
        apply_clear_health(&mut db, &pkg, wire).unwrap();
        assert_eq!(health_ids(&db), vec!["worker-c"]);

        assert!(ClearHealth::try_parse_from(["clear-health", "INVALID ID"]).is_err());
    }
}
