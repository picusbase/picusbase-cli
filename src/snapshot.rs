//! `picusbase snapshot`: the snapshot operations of console-api (`picusbase-docs/api/console-api/operations/snapshots`).

use anyhow::{bail, Result};
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use tabled::{Table, Tabled};

use crate::client::PicusClient;
use crate::commands::SnapshotCommands;

const WAIT_LIMIT: Duration = Duration::from_secs(3600);
const WARNING: &str = "Restoring replaces the records of the selected entities. Writes made while it runs are not protected. A pre-restore snapshot is created first.";

#[derive(Tabled)]
struct Row {
    id: String,
    kind: String,
    status: String,
    entities: String,
    rows: String,
    bytes: String,
    created_at: String,
    note: String,
}

fn text(value: &Value, key: &str) -> String {
    match value.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

/// Sends the request; a non-2xx answer is an error carrying the body of console-api.
fn call(client: &PicusClient, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
    let (status, body) = client.send_api(method, path, body)?;
    if !(200..300).contains(&status) {
        bail!("HTTP {status}: {body}");
    }
    Ok(serde_json::from_str(&body).unwrap_or(Value::String(body)))
}

fn print(value: &Value) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

/// Polls `path` until `status` is `succeeded` or `failed`; prints the final record and fails on `failed`.
fn wait(client: &PicusClient, path: &str, first: Value) -> Result<()> {
    let started = Instant::now();
    let mut current = first;
    loop {
        match current.get("status").and_then(Value::as_str) {
            Some("succeeded") => return print(&current),
            Some("failed") => {
                print(&current)?;
                bail!("failed: {}", text(&current, "error_code"));
            }
            _ => {}
        }
        if started.elapsed() > WAIT_LIMIT {
            bail!("still {} after {} s; stopped waiting", text(&current, "status"), WAIT_LIMIT.as_secs());
        }
        std::thread::sleep(Duration::from_secs(2));
        current = call(client, "GET", path, None)?;
    }
}

pub fn run(client: &PicusClient, project_ref: &str, command: SnapshotCommands) -> Result<()> {
    let base = format!("/platform/projects/{project_ref}/snapshots");
    match command {
        SnapshotCommands::Create { note, entities, wait: wait_for } => {
            let mut body = json!({});
            if let Some(note) = note {
                body["note"] = json!(note);
            }
            if !entities.is_empty() {
                body["entities"] = json!(entities);
            }
            let created = call(client, "POST", &base, Some(&body))?;
            if wait_for {
                let path = format!("{base}/{}", text(&created, "id"));
                wait(client, &path, created)
            } else {
                print(&created)
            }
        }
        SnapshotCommands::List { kind, limit, json: as_json } => {
            let mut query = Vec::new();
            if let Some(kind) = kind {
                query.push(format!("kind={kind}"));
            }
            if let Some(limit) = limit {
                query.push(format!("limit={limit}"));
            }
            let path = if query.is_empty() { base } else { format!("{base}?{}", query.join("&")) };
            let answer = call(client, "GET", &path, None)?;
            if as_json {
                return print(&answer);
            }
            let rows: Vec<Row> = answer
                .get("snapshots")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .map(|s| Row {
                            id: text(s, "id"),
                            kind: text(s, "kind"),
                            status: if text(s, "status") == "failed" { format!("failed ({})", text(s, "error_code")) } else { text(s, "status") },
                            entities: text(s, "entity_count"),
                            rows: text(s, "rows_total"),
                            bytes: text(s, "bytes"),
                            created_at: text(s, "created_at"),
                            note: text(s, "note"),
                        })
                        .collect()
                })
                .unwrap_or_default();
            println!("{}", Table::new(rows));
            Ok(())
        }
        SnapshotCommands::Get { id } => print(&call(client, "GET", &format!("{base}/{id}"), None)?),
        SnapshotCommands::Delete { id, yes } => {
            if !yes {
                eprintln!("Not deleted: DELETE {base}/{id}. Re-run with --yes to delete the snapshot.");
                std::process::exit(2);
            }
            print(&call(client, "DELETE", &format!("{base}/{id}"), None)?)
        }
        SnapshotCommands::Restore { id, mode, target, entities, dry_run, confirm, wait: wait_for } => {
            let target_ref = match mode.as_str() {
                "in_place" => {
                    if target.as_deref().is_some_and(|t| t != project_ref) {
                        bail!("--mode in_place restores into {project_ref}; use --mode new_project for another project");
                    }
                    project_ref.to_string()
                }
                "new_project" => match target.as_deref() {
                    Some(t) if t != project_ref => t.to_string(),
                    _ => bail!("--mode new_project needs --target <project ref> other than {project_ref}"),
                },
                other => bail!("--mode is in_place or new_project, not '{other}'"),
            };
            let mut body = json!({ "mode": mode });
            if mode == "new_project" {
                body["target_project_ref"] = json!(target_ref);
            }
            if !entities.is_empty() {
                body["entities"] = json!(entities);
            }
            if dry_run {
                body["dry_run"] = json!(true);
                return print(&call(client, "POST", &format!("{base}/{id}/restore"), Some(&body))?);
            }
            match confirm.as_deref() {
                Some(c) if c == target_ref => {}
                Some(c) => bail!("--confirm '{c}' is not the target project ({target_ref})"),
                None => bail!("{WARNING}\nNothing was sent. Review it with --dry-run, then repeat with --confirm {target_ref}"),
            }
            eprintln!("{WARNING}");
            body["confirm"] = json!(target_ref);
            let started = call(client, "POST", &format!("{base}/{id}/restore"), Some(&body))?;
            if wait_for {
                let path = format!("/platform/projects/{target_ref}/snapshot-restores/{}", text(&started, "id"));
                wait(client, &path, started)
            } else {
                print(&started)
            }
        }
        SnapshotCommands::RestoreStatus { id } => print(&call(client, "GET", &format!("/platform/projects/{project_ref}/snapshot-restores/{id}"), None)?),
    }
}
