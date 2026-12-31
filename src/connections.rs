//! `picusbase hosts` and `picusbase secrets`: what functions of a project may call and the secrets they may use
//! (`picusbase-docs/api/console-api/operations/connections`).

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::io::{IsTerminal, Read};
use tabled::{Table, Tabled};

use crate::client::PicusClient;
use crate::commands::{HostCommands, SecretCommands};
use crate::config::{is_secret_name, SECRET_NAME_RULE};

#[derive(Tabled)]
struct HostRow {
    host: String,
    secrets: String,
    added_at: String,
    added_by: String,
}

#[derive(Tabled)]
struct SecretRow {
    name: String,
    sent_to: String,
    updated_at: String,
    updated_by: String,
}

pub(crate) fn text(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or_default().to_string()
}

fn strings(value: &Value) -> Vec<String> {
    value.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect()
}

pub(crate) fn call(client: &PicusClient, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
    let (status, body) = client.send_api(method, path, body)?;
    let answer: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    if !(200..300).contains(&status) {
        match (answer["error"].as_str(), answer["code"].as_str()) {
            (Some(error), Some(code)) => bail!("{error} ({code})"),
            _ => bail!("HTTP {status}: {body}"),
        }
    }
    Ok(answer)
}

pub fn hosts(client: &PicusClient, project_ref: &str, command: HostCommands) -> Result<()> {
    let path = format!("/platform/projects/{project_ref}/connections/hosts");
    let current = call(client, "GET", &path, None)?;
    let mut hosts: Vec<String> = current["hosts"].as_array().into_iter().flatten().map(|entry| text(entry, "host")).collect();
    match command {
        HostCommands::List { json: true } => {
            println!("{}", serde_json::to_string_pretty(&current)?);
            return Ok(());
        }
        HostCommands::List { json: false } => {
            let rows = current["hosts"].as_array().into_iter().flatten().map(|entry| HostRow {
                host: text(entry, "host"),
                secrets: strings(&entry["used_by_secrets"]).join(", "),
                added_at: text(entry, "added_at"),
                added_by: text(entry, "added_by_email"),
            });
            println!("{}", Table::new(rows));
            return Ok(());
        }
        HostCommands::Add { hosts: added } => hosts.extend(added),
        HostCommands::Remove { hosts: removed } => {
            for host in &removed {
                let Some(at) = hosts.iter().position(|known| known == host) else {
                    bail!("{host} is not in the list. `picusbase hosts list` shows the addresses.");
                };
                hosts.remove(at);
            }
        }
    }
    let saved = call(client, "PUT", &path, Some(&json!({ "hosts": hosts, "revision": current["revision"] })))?;
    println!("Functions of {project_ref} may call:");
    for entry in saved["hosts"].as_array().into_iter().flatten() {
        println!("  {}", text(entry, "host"));
    }
    Ok(())
}

/// The value never comes from an argument: arguments stay in the shell history and in the process list.
fn read_value(name: &str) -> Result<String> {
    if std::io::stdin().is_terminal() {
        return rpassword::prompt_password(format!("Value of {name} (not shown): ")).context("Failed to read the value");
    }
    let mut value = String::new();
    std::io::stdin().read_to_string(&mut value).context("The value on stdin must be UTF-8 text")?;
    if let Some(line) = value.strip_suffix('\n') {
        value = line.strip_suffix('\r').unwrap_or(line).to_string();
    }
    Ok(value)
}

pub fn secrets(client: &PicusClient, project_ref: &str, command: SecretCommands) -> Result<()> {
    let base = format!("/platform/projects/{project_ref}/connections/secrets");
    match command {
        SecretCommands::List { json: as_json } => {
            let answer = call(client, "GET", &base, None)?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&answer)?);
                return Ok(());
            }
            let rows = answer["secrets"].as_array().into_iter().flatten().map(|entry| {
                let hosts = strings(&entry["hosts"]);
                SecretRow {
                    name: text(entry, "name"),
                    sent_to: if hosts.is_empty() { "(signing only)".to_string() } else { hosts.join(", ") },
                    updated_at: text(entry, "updated_at"),
                    updated_by: text(entry, "updated_by_email"),
                }
            });
            println!("{}", Table::new(rows));
            Ok(())
        }
        SecretCommands::Set { name, hosts, sign_only } => {
            if !is_secret_name(&name) {
                bail!("'{name}' is not a secret name. {SECRET_NAME_RULE}");
            }
            let hosts = if sign_only || !hosts.is_empty() {
                hosts
            } else {
                let known = call(client, "GET", &base, None)?;
                match known["secrets"].as_array().into_iter().flatten().find(|entry| entry["name"] == name.as_str()) {
                    Some(entry) => strings(&entry["hosts"]),
                    None => bail!("{name} is new: name the addresses it may be sent to with --host, or use --sign-only"),
                }
            };
            let value = read_value(&name)?;
            let saved = call(client, "PUT", &format!("{base}/{name}"), Some(&json!({ "value": value, "hosts": hosts })))?;
            let hosts = strings(&saved["hosts"]);
            println!("{name} saved, {}. Functions use it within 30 seconds.", if hosts.is_empty() { "for signing only".to_string() } else { format!("sent only to {}", hosts.join(", ")) });
            Ok(())
        }
        SecretCommands::Delete { name, yes } => {
            if !is_secret_name(&name) {
                bail!("'{name}' is not a secret name. {SECRET_NAME_RULE}");
            }
            if !yes {
                eprintln!("Not deleted. The value cannot be read back. Re-run with --yes to delete {name}.");
                std::process::exit(2);
            }
            call(client, "DELETE", &format!("{base}/{name}"), None)?;
            println!("{name} deleted. Calls that use it are refused within 30 seconds.");
            Ok(())
        }
    }
}
