//! `picusbase schedule` and `picusbase jobs`: the operations of console-api under `/schedules` and `/jobs` of a project.

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use tabled::{Table, Tabled};

use crate::client::PicusClient;
use crate::commands::{JobCommands, ScheduleCommands};
use crate::connections::{call, text};

#[derive(Tabled)]
struct ScheduleRow {
    id: String,
    name: String,
    function: String,
    cron: String,
    time_zone: String,
    next_run_at: String,
    last_run: String,
}

#[derive(Tabled)]
struct JobRow {
    id: String,
    function: String,
    source: String,
    status: String,
    runs: String,
    run_at: String,
    last_error: String,
}

fn entries(answer: &Value) -> impl Iterator<Item = &Value> {
    answer.as_array().into_iter().flatten()
}

fn or(value: String, other: &str) -> String {
    if value.is_empty() { other.to_string() } else { value }
}

pub fn schedules(client: &PicusClient, project_ref: &str, command: ScheduleCommands) -> Result<()> {
    let base = format!("/platform/projects/{project_ref}/schedules");
    let find = |wanted: &str| -> Result<(String, String)> {
        let answer = call(client, "GET", &base, None)?;
        let found = entries(&answer["schedules"]).find(|item| item["id"] == wanted || item["name"] == wanted);
        let item = found.with_context(|| format!("The project has no schedule \"{wanted}\""))?;
        Ok((text(item, "name"), format!("{base}/{}", text(item, "id"))))
    };
    match command {
        ScheduleCommands::List { json: as_json } => {
            let answer = call(client, "GET", &base, None)?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&answer)?);
                return Ok(());
            }
            let rows = entries(&answer["schedules"]).map(|item| ScheduleRow {
                id: text(item, "id"),
                name: text(item, "name"),
                function: text(item, "function"),
                cron: text(item, "cron_expression"),
                time_zone: text(item, "time_zone"),
                next_run_at: or(text(item, "next_run_at"), "paused"),
                last_run: or(text(&item["last_job"], "status"), "not run yet"),
            });
            println!("{}", Table::new(rows));
        }
        ScheduleCommands::Create { name, cron, function, time_zone, params } => {
            let params: Value = serde_json::from_str(&params).context("--params is not JSON")?;
            let body = json!({ "name": name, "function": function, "cron_expression": cron, "time_zone": time_zone, "params": params });
            let item = call(client, "POST", &base, Some(&body))?;
            println!("Schedule \"{}\" created: {}. Next run: {}", text(&item, "name"), text(&item, "id"), text(&item, "next_run_at"));
        }
        ScheduleCommands::Pause { schedule } => {
            let (name, path) = find(&schedule)?;
            call(client, "PATCH", &path, Some(&json!({ "enabled": false })))?;
            println!("Schedule \"{name}\" paused");
        }
        ScheduleCommands::Resume { schedule } => {
            let (name, path) = find(&schedule)?;
            let item = call(client, "PATCH", &path, Some(&json!({ "enabled": true })))?;
            println!("Schedule \"{name}\" resumed. Next run: {}", text(&item, "next_run_at"));
        }
        ScheduleCommands::Run { schedule } => {
            let (name, path) = find(&schedule)?;
            let answer = call(client, "POST", &format!("{path}/run"), None)?;
            let job = text(&answer["job"], "id");
            if answer["created"] != true {
                bail!("The previous run of \"{name}\" is not finished: job {job}");
            }
            println!("Job {job} created");
        }
        ScheduleCommands::Delete { schedule } => {
            let (name, path) = find(&schedule)?;
            call(client, "DELETE", &path, None)?;
            println!("Schedule \"{name}\" deleted");
        }
    }
    Ok(())
}

/// The id goes into the address as it is.
fn check_id(id: &str) -> Result<()> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        bail!("\"{id}\" is not a job id; `jobs list` shows them");
    }
    Ok(())
}

pub fn jobs(client: &PicusClient, project_ref: &str, command: JobCommands) -> Result<()> {
    let base = format!("/platform/projects/{project_ref}/jobs");
    match command {
        JobCommands::List { status, function, limit, json: as_json } => {
            let mut query = format!("limit={limit}");
            for (name, value) in [("status", status), ("function", function)] {
                if let Some(value) = value {
                    if !value.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) {
                        bail!("--{name}: \"{value}\" is not a valid value");
                    }
                    query.push_str(&format!("&{name}={value}"));
                }
            }
            let answer = call(client, "GET", &format!("{base}?{query}"), None)?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&answer)?);
                return Ok(());
            }
            let rows = entries(&answer["jobs"]).map(|item| JobRow {
                id: text(item, "id"),
                function: text(item, "function"),
                source: text(item, "source"),
                status: text(item, "status"),
                runs: format!("{} of {}", item["attempts"], item["max_attempts"]),
                run_at: text(item, "run_at"),
                last_error: text(item, "last_error").chars().take(60).collect(),
            });
            println!("{}", Table::new(rows));
        }
        JobCommands::Retry { id } => {
            check_id(&id)?;
            let job = call(client, "POST", &format!("{base}/{id}/retry"), None)?;
            println!("Job {id}: {}", text(&job, "status"));
        }
        JobCommands::Cancel { id } => {
            check_id(&id)?;
            let job = call(client, "POST", &format!("{base}/{id}/cancel"), None)?;
            println!("Job {id}: {}", text(&job, "status"));
        }
    }
    Ok(())
}
