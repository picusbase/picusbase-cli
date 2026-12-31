//! `picusbase keys`: API keys of a project (`create_project_key`, `list_project_keys`, `revoke_project_key`).

use anyhow::{bail, Result};
use serde_json::{json, Value};
use tabled::{Table, Tabled};

use crate::client::PicusClient;
use crate::commands::KeyCommands;
use crate::connections::{call, text};

#[derive(Tabled)]
struct KeyRow {
    id: String,
    name: String,
    starts_with: String,
    roles: String,
    status: String,
    expires_at: String,
    last_used_at: String,
}

fn entries(answer: &Value) -> impl Iterator<Item = &Value> {
    answer.as_array().into_iter().flatten()
}

pub fn run(client: &PicusClient, project_ref: &str, command: KeyCommands) -> Result<()> {
    let base = format!("/platform/v1/projects/{project_ref}/keys");
    match command {
        KeyCommands::List { json: as_json } => {
            let keys = call(client, "GET", &base, None)?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&keys)?);
                return Ok(());
            }
            let or = |value: String, other: &str| if value.is_empty() { other.to_string() } else { value };
            let rows = entries(&keys).map(|key| KeyRow {
                id: text(key, "id"),
                name: text(key, "name"),
                starts_with: text(key, "key_prefix"),
                roles: entries(&key["roles"]).map(|role| or(text(role, "name"), "(deleted)")).collect::<Vec<_>>().join(", "),
                status: text(key, "status"),
                expires_at: or(text(key, "expires_at"), "never"),
                last_used_at: or(text(key, "last_used_at"), "not used yet"),
            });
            println!("{}", Table::new(rows));
        }
        KeyCommands::Create { name, roles, expires } => {
            let known = call(client, "GET", &format!("/authz/projects/{project_ref}/roles"), None)?;
            let mut role_ids = Vec::new();
            for role in &roles {
                match entries(&known).find(|entry| entry["name"] == role.as_str()) {
                    Some(entry) => role_ids.push(text(entry, "id")),
                    None => bail!("{project_ref} has no role '{role}'. Its roles: {}", entries(&known).map(|entry| text(entry, "name")).collect::<Vec<_>>().join(", ")),
                }
            }
            let days: Option<u32> = expires.parse().ok();
            let key = call(client, "POST", &base, Some(&json!({ "name": name, "role_ids": role_ids, "expires_in_days": days })))?;
            eprintln!("Key '{}' created, {}. Store it now: it cannot be shown again.", text(&key, "name"), match key["expires_at"].as_str() {
                Some(at) => format!("valid until {at}"),
                None => "without an expiry date".to_string(),
            });
            println!("{}", text(&key, "secret"));
        }
        KeyCommands::Revoke { key, yes } => {
            let keys = call(client, "GET", &base, None)?;
            let found: Vec<&Value> = entries(&keys).filter(|entry| entry["status"] != "revoked" && (entry["id"] == key.as_str() || entry["name"] == key.as_str())).collect();
            let [found] = found[..] else {
                bail!("{} keys match '{key}'. `picusbase keys list` shows the ids.", found.len());
            };
            let name = text(found, "name");
            if !yes {
                eprintln!("Not revoked. Systems that use '{name}' would stop working. Re-run with --yes to revoke it.");
                std::process::exit(2);
            }
            call(client, "DELETE", &format!("{base}/{}", text(found, "id")), None)?;
            println!("'{name}' revoked. It stops working within 60 seconds.");
        }
    }
    Ok(())
}
