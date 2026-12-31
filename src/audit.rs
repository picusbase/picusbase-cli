//! `picusbase audit list`: who did what in a project (`list_audit_events` of console-api).

use anyhow::Result;
use serde_json::{json, Value};
use tabled::{Table, Tabled};

use crate::client::PicusClient;
use crate::commands::AuditCommands;
use crate::connections::{call, text};

const PAGE: usize = 200;

#[derive(Tabled)]
struct Row {
    time: String,
    person: String,
    event: String,
    object: String,
    result: String,
    changes: String,
    source: String,
}

fn encode(value: &str) -> String {
    let plain = |byte: &u8| byte.is_ascii_alphanumeric() || b"-_.~".contains(byte);
    value.bytes().map(|byte| if plain(&byte) { (byte as char).to_string() } else { format!("%{byte:02X}") }).collect()
}

fn row(event: &Value) -> Row {
    let count = event["count"].as_u64().unwrap_or(1);
    let or_none = |value: String| if value.is_empty() { "none".to_string() } else { value };
    let changes = event["changes"].as_array().into_iter().flatten();
    let changes: Vec<String> = changes.map(|c| format!("{}: {} -> {}", text(c, "field"), or_none(text(c, "before")), or_none(text(c, "after")))).collect();
    let (source, label) = (text(event, "source"), text(event, "source_label"));
    Row {
        time: text(event, "at"),
        person: text(&event["actor"], "label"),
        event: if count > 1 { format!("{} x{count}", text(event, "event")) } else { text(event, "event") },
        object: text(&event["object"], "label"),
        result: text(event, "result"),
        changes: changes.join("\n"),
        source: if label.is_empty() { source } else { format!("{source}: {label}") },
    }
}

pub fn run(client: &PicusClient, project_ref: &str, command: AuditCommands) -> Result<()> {
    let AuditCommands::List { since, until, category, event, result, person, search, limit, json: as_json } = command;
    let mut query = format!("since={}", encode(&since));
    for (name, value) in [("until", until), ("category", category), ("event", event), ("result", result), ("actor_id", person), ("q", search)] {
        if let Some(value) = value {
            query.push_str(&format!("&{name}={}", encode(&value)));
        }
    }
    let limit = limit as usize;
    let (mut events, mut before, mut incomplete): (Vec<Value>, Option<String>, bool) = (Vec::new(), None, false);
    while events.len() < limit {
        let mut path = format!("/platform/projects/{project_ref}/audit-events?{query}&limit={}", PAGE.min(limit - events.len()));
        if let Some(cursor) = &before {
            path.push_str(&format!("&before={}", encode(cursor)));
        }
        let answer = call(client, "GET", &path, None)?;
        events.extend(answer["events"].as_array().cloned().unwrap_or_default());
        incomplete |= answer["incomplete"].as_array().is_some_and(|list| !list.is_empty());
        before = answer["next_before"].as_str().map(str::to_string);
        if before.is_none() {
            break;
        }
    }
    if as_json {
        println!("{}", serde_json::to_string_pretty(&json!({ "events": events, "next_before": before, "incomplete": if incomplete { vec!["sign_in"] } else { vec![] } }))?);
        return Ok(());
    }
    println!("{}", Table::new(events.iter().map(row)));
    if incomplete {
        eprintln!("Sign-in events could not be read, so they are missing above");
    }
    if before.is_some() {
        eprintln!("There are older events: raise --limit or shorten --since");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::encode;

    #[test]
    fn encodes_times_and_cursors() {
        assert_eq!(encode("2026-12-31T10:00:00+07:00"), "2026-12-31T10%3A00%3A00%2B07%3A00");
        assert_eq!(encode("24h"), "24h");
        assert_eq!(encode("Bình"), "B%C3%ACnh");
    }
}
