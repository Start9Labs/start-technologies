use std::collections::{BTreeMap, HashMap};

use chrono::offset::Utc;
use chrono::DateTime;
use clap::Parser;
use rpc_toolkit::{from_fn_async_local, HandlerExt, ParentHandler};
use serde::{Deserialize, Serialize};
use uciedit::{parse_all, Arena, Line, LockedConfig, Token};

use crate::prelude::*;
use crate::utils::{DeserializeStdin, HandlerExtSerde};
use crate::CtrlContext;

pub fn uci<C: CtrlContext>() -> ParentHandler<C> {
    ParentHandler::new()
        .subcommand(
            "get",
            from_fn_async_local(get::<C>).with_display_serializable(),
        )
        .subcommand(
            "set",
            from_fn_async_local(set::<C>)
                .with_display_serializable()
                .with_about(
                    "Replace whole UCI config files: sections and options left out are deleted",
                ),
        )
        .subcommand(
            "edit",
            from_fn_async_local(edit::<C>).with_display_serializable(),
        )
}

#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct Section {
    pub ty: String,
    /// Null writes an anonymous section.
    #[serde(deserialize_with = "Option::deserialize")]
    #[visit(input_wire = "Option<String>", type_attributes(visit::input_wire))]
    pub name: Option<String>,
    pub options: HashMap<String, String>,
    pub lists: HashMap<String, Vec<String>>,
}
rpc_toolkit::reflect_ts!(Section);

#[derive(Debug, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct UciFile {
    pub sections: Vec<Section>,
    pub modified: Option<DateTime<Utc>>,
}
rpc_toolkit::reflect_ts!(UciFile);

type UciFiles = BTreeMap<String, UciFile>;

#[derive(Parser, Serialize, Deserialize, visit_rs::VisitFields)]
pub struct GetArgs {
    names: Vec<String>,
}
rpc_toolkit::reflect_ts!(GetArgs);

#[instrument(skip_all)]
pub async fn get<C: CtrlContext>(ctx: C, GetArgs { names }: GetArgs) -> Result<UciFiles, Error> {
    let arena = Arena::new();
    let cfgs = parse_all(ctx.uci_root(), &arena, &names).await?;
    let mut files = UciFiles::new();
    for (name, cfg) in cfgs.iter() {
        let mut sections = Vec::new();
        for section in &cfg.sections {
            let ty = section.ty().into_owned();
            let name = section.name().map(|n| n.into_owned());
            let mut options = HashMap::new();
            let mut lists = HashMap::<_, Vec<_>>::new();
            for line in &section.lines {
                match line {
                    Line::Option { option, value, .. } => {
                        options.insert(option.unquoted_string(), value.unquoted_string());
                    }
                    Line::List { list, item, .. } => {
                        lists
                            .entry(list.unquoted_string())
                            .or_default()
                            .push(item.unquoted_string());
                    }
                    _ => (),
                }
            }
            sections.push(Section {
                ty,
                name,
                options,
                lists,
            })
        }
        files.insert(
            name.into(),
            UciFile {
                sections,
                modified: cfg.modified,
            },
        );
    }
    Ok(files)
}

#[instrument(skip_all)]
pub async fn set<C: CtrlContext>(
    ctx: C,
    DeserializeStdin(files): DeserializeStdin<UciFiles>,
) -> Result<BTreeMap<String, DateTime<Utc>>, Error> {
    // Lock all the files at once.
    // We do it in lexicographic order so that deadlocks are impossible.
    let mut locked_files = Vec::new();
    for (name, input) in files {
        let path = ctx.uci_root().join(&name);
        locked_files.push((name, input, LockedConfig::open(path).await?));
    }
    let mut files = locked_files;

    // Check all the modified times.
    for (_, input, file) in &mut files {
        if let Some(expected) = input.modified {
            file.check_modified(expected).await?;
        }
    }

    // Actually write the sections.
    let mut output = BTreeMap::new();
    let mut result = Ok(());
    for (name, input, mut file) in files {
        let arena = Arena::new();
        let mut cfg = file
            .parse(&arena)
            .await
            .unwrap_or_else(|_| uciedit::Config::new(&arena));
        cfg.sections.clear();
        for input_section in input.sections {
            let mut section = uciedit::Section::new(
                &arena,
                arena.alloc(input_section.ty),
                input_section.name.map(|n| arena.alloc(n).as_str()),
            );
            for (option, value) in input_section.options {
                section.lines.push(uciedit::Line::Option {
                    option: Token::from_string(option, &arena),
                    value: Token::from_string(value, &arena),
                    comment: uciedit::LineComment::None,
                })
            }
            for (list, items) in input_section.lists {
                let list = Token::from_string(list, &arena);
                for item in items {
                    section.lines.push(uciedit::Line::List {
                        list,
                        item: Token::from_string(item, &arena),
                        comment: uciedit::LineComment::None,
                    })
                }
            }
            cfg.sections.push(section);
        }
        result = result.and(file.dump(&cfg).await);
        if let Ok(modified) = file.get_modified().await {
            output.insert(name, modified);
        }
    }

    result?;
    Ok(output)
}

#[instrument(skip_all)]
pub async fn edit<C: CtrlContext>(
    ctx: C,
    args: GetArgs,
) -> Result<BTreeMap<String, DateTime<Utc>>, Error> {
    let current_files = get(ctx.clone(), args).await?;
    let modified_files = crate::utils::edit_in_editor(&current_files)?;
    set(ctx, DeserializeStdin(modified_files)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacement_requires_a_section_name_or_explicit_null() {
        let mut request = serde_json::json!({
            "network": {
                "sections": [{ "ty": "interface", "options": {}, "lists": {} }]
            }
        });
        assert!(serde_json::from_value::<UciFiles>(request.clone()).is_err());

        request["network"]["sections"][0]["name"] = serde_json::Value::Null;
        let files = serde_json::from_value::<UciFiles>(request).unwrap();
        assert!(files["network"].sections[0].name.is_none());
    }
}
