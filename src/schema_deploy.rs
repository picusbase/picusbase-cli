//! `picusbase deploy schema` — deploy the data layer of a bundle directory into a project:
//! `doctypes/<code>/*.yaml` (entities), `roles/<code>/role.yaml`, `functions/<code>/`,
//! `automations/*.json`, `ai_agent/agents/*.yaml`. UI lives in separate frontends
//! (`picusbase deploy app`).
//!
//! Role → permission resolution runs server-side (`POST .../schema/roles`, same crate the
//! platform validates with); the merged `permissions.yaml` files come back and are written to disk
//! before each entity is defined, drafted and published.
use anyhow::{bail, Context, Result};
use reqwest::blocking::Client;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::client::PicusClient;

pub struct SchemaDeployOptions {
    pub skip_functions: bool,
    pub no_publish: bool,
    pub bound_user_id: Option<String>,
    /// Check and report only: nothing is written to the project.
    pub dry_run: bool,
    /// A failing function does not stop the others; every failure is reported at the end.
    pub keep_going: bool,
    /// Entities and functions that match the published version are deployed too.
    pub force: bool,
    /// Accept dropping the column of a field that doctype.yaml no longer lists.
    pub confirm_drop_columns: bool,
    /// Accept blocking writes while a unique key is built on a large table.
    pub confirm_large_table: bool,
}

/// Roles the platform provides in every project; a permission naming one without a `role.yaml` is normal.
const BUILT_IN_ROLES: [&str; 4] = ["admin", "anon", "authenticated", "project-members"];

/// The server warns about every role named in a `permissions.yaml` that has no `roles/<x>/role.yaml`.
fn is_built_in_role_warning(warning: &str) -> bool {
    warning
        .strip_prefix("role '")
        .and_then(|rest| rest.split('\'').next())
        .is_some_and(|name| BUILT_IN_ROLES.contains(&name))
}

/// Names for a summary line: all of them up to `limit`, then how many were left out.
fn list_names(names: &[String], limit: usize) -> String {
    if names.len() <= limit {
        names.join(", ")
    } else {
        format!("{}, … and {} more", names[..limit].join(", "), names.len() - limit)
    }
}

struct Api<'a> {
    http: Client,
    base: String,
    project_ref: &'a str,
    client: &'a PicusClient,
}

impl Api<'_> {
    fn token(&self) -> Result<String> {
        self.client.bearer_token()
    }

    fn url(&self, path: &str) -> String {
        format!("{}/platform/projects/{}{path}", self.base, self.project_ref)
    }

    fn send(&self, request: reqwest::blocking::RequestBuilder, what: &str) -> Result<Value> {
        let res = request.bearer_auth(self.token()?).send().with_context(|| format!("{what}: request failed"))?;
        let status = res.status();
        let body = res.text().unwrap_or_default();
        if !status.is_success() {
            bail!("{what} failed ({status}): {body}");
        }
        Ok(serde_json::from_str(&body).unwrap_or(Value::Null))
    }

    fn post(&self, path: &str, body: &Value, what: &str) -> Result<Value> {
        self.send(self.http.post(self.url(path)).json(body), what)
    }

    fn get(&self, path: &str, what: &str) -> Result<Value> {
        self.send(self.http.get(self.url(path)), what)
    }
}

type Files = BTreeMap<String, String>;

/// `<parent>/<code>/*.yaml` → code → (filename → content).
fn scan_yaml_dirs(parent: &Path) -> Result<BTreeMap<String, Files>> {
    let mut out = BTreeMap::new();
    if !parent.is_dir() {
        return Ok(out);
    }
    for entry in std::fs::read_dir(parent).with_context(|| format!("Failed to read {}", parent.display()))? {
        let dir = entry?.path();
        if !dir.is_dir() {
            continue;
        }
        let code = dir.file_name().unwrap().to_string_lossy().to_string();
        let mut files = Files::new();
        for file in std::fs::read_dir(&dir)? {
            let path = file?.path();
            if path.extension().and_then(|e| e.to_str()) == Some("yaml") {
                files.insert(path.file_name().unwrap().to_string_lossy().to_string(), std::fs::read_to_string(&path)?);
            }
        }
        if !files.is_empty() {
            out.insert(code, files);
        }
    }
    Ok(out)
}

fn yaml_to_json(text: &str, what: &str) -> Result<Value> {
    let value: serde_yaml::Value = serde_yaml::from_str(text).with_context(|| format!("Invalid YAML in {what}"))?;
    Ok(serde_json::to_value(value)?)
}

/// Entities referenced by a `relation` field are defined first where there is an order to follow. Entities that
/// reference each other have none, and the server accepts a relation to an entity defined later, so they go in
/// name order.
fn deploy_order(doctypes: &BTreeMap<String, Value>) -> Vec<String> {
    let deps: BTreeMap<&str, BTreeSet<&str>> = doctypes
        .iter()
        .map(|(code, doc)| {
            let targets = doc["fields"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|f| f["data_type"] == "relation")
                .filter_map(|f| f["validation_rules"]["target_entity_code"].as_str())
                .filter(|target| *target != code && doctypes.contains_key(*target))
                .collect();
            (code.as_str(), targets)
        })
        .collect();
    let mut order: Vec<String> = Vec::new();
    let mut done: HashSet<&str> = HashSet::new();
    loop {
        let ready: Vec<&str> = deps
            .iter()
            .filter(|(code, targets)| !done.contains(*code) && targets.iter().all(|t| done.contains(t)))
            .map(|(code, _)| *code)
            .collect();
        if ready.is_empty() {
            break;
        }
        for code in ready {
            done.insert(code);
            order.push(code.to_string());
        }
    }
    let cyclic: Vec<String> = deps.keys().filter(|c| !done.contains(*c)).map(|c| c.to_string()).collect();
    if !cyclic.is_empty() {
        println!(
            "  (entities that reference each other: {} — deployed in name order; the server accepts relations to entities defined later)",
            cyclic.join(", ")
        );
        order.extend(cyclic);
    }
    order
}

/// The `define_entity` body of a doctype: the server takes `is_unique` only as a group in `unique`.
fn entity_definition(doctype: &Value, options: &SchemaDeployOptions) -> Value {
    let mut definition = doctype.clone();
    let mut unique = doctype["unique"].as_array().cloned().unwrap_or_default();
    for field in doctype["fields"].as_array().into_iter().flatten().filter(|f| f["is_unique"] == true) {
        let group = json!([field["field_code"]]);
        if !unique.contains(&group) {
            unique.push(group);
        }
    }
    if !unique.is_empty() {
        definition["unique"] = json!(unique);
    }
    if options.confirm_drop_columns {
        definition["confirm_drop_columns"] = json!(true);
    }
    if options.confirm_large_table {
        definition["confirm_large_table"] = json!(true);
    }
    definition
}

/// The server replaces the whole `unique` list, so a doctype that only marks fields with `is_unique` would drop the
/// keys added in Console. Those are sent along; only a `unique` in doctype.yaml removes keys.
fn keep_undeclared_keys(api: &Api, code: &str, doctype: &Value, definition: &mut Value) -> Result<()> {
    if doctype["unique"].is_array() || !definition["unique"].is_array() {
        return Ok(());
    }
    let mut trial = definition.clone();
    trial["dry_run"] = json!(true);
    let plan = api.post("/entities", &trial, &format!("check entity '{code}'")).map_err(explain_define_error)?;
    // A key that is only rebuilt, because its field changed type, is in both lists.
    let declared = definition["unique"].as_array().cloned().unwrap_or_default();
    let kept: Vec<Value> = undeclared_keys(doctype, &plan).into_iter().filter(|group| !declared.contains(group)).collect();
    if kept.is_empty() {
        return Ok(());
    }
    println!(
        "  ⚠️  {code}: kept unique key {}, which doctype.yaml does not declare; to remove it, add `unique: []` to doctypes/{code}/doctype.yaml",
        key_names(&kept)
    );
    if let Some(unique) = definition["unique"].as_array_mut() {
        unique.extend(kept);
    }
    Ok(())
}

/// Unique keys the plan drops although all their fields stay.
fn undeclared_keys(doctype: &Value, plan: &Value) -> Vec<Value> {
    let fields: HashSet<&str> = doctype["fields"].as_array().into_iter().flatten().filter_map(|f| f["field_code"].as_str()).collect();
    plan["index_changes"]["dropped"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|index| index["kind"] == "unique")
        .map(|index| index["fields"].clone())
        .filter(|group| group.as_array().into_iter().flatten().all(|f| f.as_str().is_some_and(|f| fields.contains(f))))
        .collect()
}

fn key_names(groups: &[Value]) -> String {
    let names: Vec<String> = groups
        .iter()
        .map(|group| format!("({})", group.as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")))
        .collect();
    names.join(", ")
}

fn define_entity(api: &Api, code: &str, definition: &Value) -> Result<Value> {
    let result = api.post("/entities", definition, &format!("define entity '{code}'")).map_err(explain_define_error)?;
    for verb in ["added", "dropped"] {
        for index in result["index_changes"][verb].as_array().into_iter().flatten() {
            let fields: Vec<&str> = index["fields"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            let kind = match index["kind"].as_str() {
                Some("unique") => "unique key",
                Some("auto") => "automatic index",
                _ => "index",
            };
            println!("  ~ {code}: {verb} {kind} ({})", fields.join(", "));
        }
    }
    Ok(result)
}

/// What the answer to a doctype's definition says the server did not do with its keys.
fn index_warning(code: &str, definition: &Value, result: &Value) -> Option<String> {
    if result.get("index_changes").is_none() {
        let declared = ["unique", "indexes"].iter().any(|key| definition[*key].as_array().is_some_and(|groups| !groups.is_empty()));
        return declared.then(|| {
            format!("{code}: the server ignored `unique`/`indexes`, no key or index was created; once it is upgraded, deploy again with --force")
        });
    }
    if definition.get("unique").is_some() {
        return None;
    }
    let kept = result["unique"].as_array()?;
    (!kept.is_empty()).then(|| {
        format!(
            "{code}: doctype.yaml declares no unique key but the server still enforces {}; to remove them, add `unique: []` to doctypes/{code}/doctype.yaml",
            key_names(kept)
        )
    })
}

/// Builds the missing indexes of a skipped entity from the server's own definition: the yaml may
/// lack fields added in Console, and this call must never drop anything.
fn build_pending_indexes(api: &Api, code: &str, options: &SchemaDeployOptions) -> Result<()> {
    let mut definition = api.get(&format!("/entities/{code}"), &format!("read entity '{code}'"))?;
    if let Some(body) = definition.as_object_mut() {
        body.remove("unique");
        body.remove("indexes");
    }
    if options.confirm_large_table {
        definition["confirm_large_table"] = json!(true);
    }
    match define_entity(api, code, &definition) {
        Err(error) if format!("{error:#}").contains("(409") => println!("  ⚠️  {code}: indexes not built: {error:#}"),
        result => {
            result?;
        }
    }
    Ok(())
}

fn explain_define_error(error: anyhow::Error) -> anyhow::Error {
    let message = error.to_string();
    let body: Value = message.find('{').and_then(|start| serde_json::from_str(&message[start..]).ok()).unwrap_or_default();
    let hint = match body["code"].as_str() {
        Some("duplicate_values" | "value_too_long") => {
            let values: Vec<String> = body["values"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|row| {
                    let parts: Vec<String> = row["value"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_string))
                        .collect();
                    format!("\n  {} ({} rows)", parts.join(", "), row["count"])
                })
                .collect();
            format!("fix these records, then deploy again:{}", values.concat())
        }
        Some("large_table") => "this blocks writes while the unique key is built: re-run with --confirm-large-table to accept".to_string(),
        _ if message.contains("dropped_columns") => {
            "this drops a field's column and its data: re-run with --confirm-drop-columns to accept".to_string()
        }
        _ => return error,
    };
    error.context(hint)
}

/// Codes of the entities that still miss an index their definition asks for.
fn indexes_pending(api: &Api) -> Result<HashSet<String>> {
    Ok(api
        .get("/entities?indexes=true", "list entities")?
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["indexes_pending"] == true)
        .filter_map(|row| row["entity_code"].as_str().map(str::to_string))
        .collect())
}

/// Entities whose published version was made from exactly these files, read 8 at a time.
fn unchanged_entities(api: &Api, entities: &BTreeMap<String, Files>) -> BTreeSet<String> {
    let codes: Vec<&String> = entities.keys().collect();
    std::thread::scope(|scope| {
        let workers: Vec<_> = codes
            .chunks(codes.len().div_ceil(8).max(1))
            .map(|chunk| {
                scope.spawn(move || {
                    chunk.iter().filter(|code| published_files(api, code).as_ref() == entities.get(**code)).map(|code| code.to_string()).collect::<Vec<_>>()
                })
            })
            .collect();
        workers.into_iter().flat_map(|worker| worker.join().unwrap_or_default()).collect()
    })
}

/// Files of the published version; `None` when there is none or it cannot be read, so the entity is deployed.
fn published_files(api: &Api, code: &str) -> Option<Files> {
    let active = api.get(&format!("/builder/entity/{code}/active"), "read published version").ok()?;
    let id = active["id"].as_str()?;
    let mut version = api.get(&format!("/builder/entity/{code}/versions/{id}/preview"), "read published files").ok()?;
    serde_json::from_value(version["source_yaml"].take()).ok()
}

fn jwt_subject(token: &str) -> Option<String> {
    use base64::Engine;
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
    serde_json::from_slice::<Value>(&bytes).ok()?.get("sub")?.as_str().map(str::to_string)
}

pub fn run(
    client: &PicusClient,
    bundle_dir: &Path,
    project_ref: &str,
    personal_token: Option<String>,
    options: SchemaDeployOptions,
) -> Result<()> {
    if !bundle_dir.is_dir() {
        bail!("Bundle directory not found: {}", bundle_dir.display());
    }
    let api = Api { http: Client::new(), base: client.base_url().trim_end_matches('/').to_string(), project_ref, client };

    let doctypes_dir = bundle_dir.join("doctypes");
    let mut entities = scan_yaml_dirs(&doctypes_dir)?;
    let roles: BTreeMap<String, String> = scan_yaml_dirs(&bundle_dir.join("roles"))?
        .into_iter()
        .filter_map(|(code, mut files)| files.remove("role.yaml").map(|text| (code, text)))
        .collect();
    println!("Found {} entities, {} roles in {}", entities.len(), roles.len(), bundle_dir.display());

    if !["doctypes", "roles", "functions"].iter().any(|dir| bundle_dir.join(dir).is_dir()) {
        bail!("{} is not a bundle: it has no doctypes/, roles/ or functions/ directory", bundle_dir.display());
    }
    // The server refuses an entity without these files; a dry run has to say so too. `permissions.yaml`
    // can be left out when roles/ generates it.
    let missing = missing_entity_files(&entities, !roles.is_empty());
    if !missing.is_empty() {
        bail!("The server would refuse these entity files, which are missing:\n  {}", missing.join("\n  "));
    }

    // Everything a function build can be rejected for is checked before the first write, so a bad
    // function stops the deploy before entities and roles are published, not halfway through.
    let mut failed_functions: Vec<(PathBuf, String)> = Vec::new();
    let mut deployable: Vec<PathBuf> = Vec::new();
    let scan = scan_functions(&bundle_dir.join("functions"))?;
    if !options.skip_functions {
        deployable = scan.dirs.clone();
        let failures = preflight_functions(&scan.dirs);
        if !failures.is_empty() {
            // A dry run reports them in its own summary.
            if !options.dry_run {
                println!("\nFunctions that cannot be built:\n{}", describe_failures(&failures));
            }
            if !options.keep_going && !options.dry_run {
                bail!(
                    "{} function(s) cannot be built, so nothing was deployed. Fix them, or use --skip-functions, or --keep-going to deploy the rest.",
                    failures.len()
                );
            }
            deployable.retain(|dir| !failures.iter().any(|(failed, _)| failed == dir));
            failed_functions.extend(failures);
        }
    }

    if options.dry_run {
        return dry_run(&api, bundle_dir, &entities, roles.len(), &scan, &failed_functions, options.skip_functions);
    }

    if !entities.is_empty() {
        println!("\nRoles & permissions:");
        let result = api.post("/schema/roles", &json!({ "entities": entities, "roles": roles }), "resolve roles")?;
        for role in result["roles"].as_array().into_iter().flatten() {
            let action = role["action"].as_str().unwrap_or("");
            if action != "exists" && action != "system" {
                println!("  {action} role '{}'", role["role"].as_str().unwrap_or("?"));
            }
        }
        for warning in result["warnings"].as_array().into_iter().flatten() {
            let warning = warning.as_str().unwrap_or_default();
            if !is_built_in_role_warning(warning) {
                println!("  ⚠️  {warning}");
            }
        }
        let generated: HashMap<String, String> = serde_json::from_value(result["generated_permissions"].clone()).unwrap_or_default();
        for (code, text) in &generated {
            if entities.get(code).and_then(|f| f.get("permissions.yaml")) != Some(text) {
                std::fs::write(doctypes_dir.join(code).join("permissions.yaml"), text)?;
                println!("  ~ doctypes/{code}/permissions.yaml regenerated from roles/");
            }
            entities.entry(code.clone()).or_default().insert("permissions.yaml".to_string(), text.clone());
        }

        let doctypes: BTreeMap<String, Value> = entities
            .iter()
            .map(|(code, files)| {
                let text = files.get("doctype.yaml").with_context(|| format!("doctypes/{code}/doctype.yaml is missing"))?;
                Ok((code.clone(), yaml_to_json(text, &format!("doctypes/{code}/doctype.yaml"))?))
            })
            .collect::<Result<_>>()?;

        println!("\nEntities:");
        let unchanged = if options.force { BTreeSet::new() } else { unchanged_entities(&api, &entities) };
        if !unchanged.is_empty() {
            let names: Vec<&str> = unchanged.iter().map(String::as_str).collect();
            println!("  = {} unchanged, skipped (--force deploys them): {}", names.len(), names.join(", "));
        }
        let pending = if unchanged.is_empty() { HashSet::new() } else { indexes_pending(&api)? };
        let mut invalid = Vec::new();
        for code in deploy_order(&doctypes) {
            if unchanged.contains(&code) {
                if pending.contains(&code) {
                    build_pending_indexes(&api, &code, &options)?;
                }
                continue;
            }
            let mut definition = entity_definition(&doctypes[&code], &options);
            keep_undeclared_keys(&api, &code, &doctypes[&code], &mut definition)?;
            let result = define_entity(&api, &code, &definition)?;
            if let Some(warning) = index_warning(&code, &definition, &result) {
                println!("  ⚠️  {warning}");
            }
            let draft = api.post(
                &format!("/builder/entity/{code}/versions"),
                &json!({ "files": entities[&code] }),
                &format!("draft entity '{code}'"),
            )?;
            let seq = draft["version_seq"].as_i64().unwrap_or(-1);
            if draft["validation_status"] != "valid" {
                println!("  ✗ {code} v{seq}: {}", draft["validation_errors"]);
                invalid.push(code);
                continue;
            }
            // Every deploy adds a version, so v1 is an entity the project did not have.
            let kind = if seq == 1 { "new" } else { "new version" };
            if options.no_publish {
                println!("  ✓ {code} v{seq} drafted ({kind})");
                continue;
            }
            let id = draft["id"].as_str().unwrap_or_default();
            api.post(&format!("/builder/entity/{code}/versions/{id}/publish"), &Value::Null, &format!("publish entity '{code}'"))?;
            println!("  ✓ {code} v{seq} ({kind})");
        }
        if !invalid.is_empty() {
            bail!("{} entity version(s) failed validation: {}", invalid.len(), invalid.join(", "));
        }
    }

    if options.skip_functions {
        println!("\nFunctions: skipped (--skip-functions)");
    } else {
        failed_functions.extend(deploy_functions(&scan, &deployable, client, project_ref, personal_token, options.keep_going, options.force)?);
    }
    restore_automations(&api, &bundle_dir.join("automations"))?;
    let bound_user = options.bound_user_id.or_else(|| api.token().ok().and_then(|t| jwt_subject(&t)));
    restore_ai_agents(&api, &bundle_dir.join("ai_agent").join("agents"), bound_user.as_deref())?;

    if !failed_functions.is_empty() {
        bail!("Deployed, except {} function(s) that failed:\n{}", failed_functions.len(), describe_failures(&failed_functions));
    }
    println!("\nDone.");
    Ok(())
}

/// Failures grouped by reason, so 75 functions missing the same dependency read as one line.
fn describe_failures(failures: &[(PathBuf, String)]) -> String {
    let mut groups: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for (dir, reason) in failures {
        groups.entry(reason.as_str()).or_default().push(dir_name(dir));
    }
    groups
        .into_iter()
        .map(|(reason, names)| format!("  ✗ {} function(s): {reason}\n      {}", names.len(), list_names(&names, 6)))
        .collect::<Vec<_>>()
        .join("\n")
}

/// `doctypes/<code>/<file>` for every file of an entity that the server requires and the bundle lacks.
fn missing_entity_files(entities: &BTreeMap<String, Files>, has_roles: bool) -> Vec<String> {
    let mut required = vec!["doctype.yaml", "views.yaml", "lifecycle.yaml"];
    if !has_roles {
        required.push("permissions.yaml");
    }
    entities
        .iter()
        .flat_map(|(code, files)| {
            required.iter().filter(|name| !files.contains_key(**name)).map(move |name| format!("doctypes/{code}/{name}"))
        })
        .collect()
}

fn dir_name(dir: &Path) -> String {
    dir.file_name().map(|name| name.to_string_lossy().to_string()).unwrap_or_else(|| dir.display().to_string())
}

/// `--dry-run`: what a real run would create or update, from the bundle and read-only calls. Roles are
/// not resolved here: that call writes.
fn dry_run(
    api: &Api,
    bundle_dir: &Path,
    entities: &BTreeMap<String, Files>,
    role_files: usize,
    scan: &FunctionScan,
    failed_functions: &[(PathBuf, String)],
    skip_functions: bool,
) -> Result<()> {
    println!("\nDry run: nothing is written to project {}.", api.project_ref);

    if !entities.is_empty() {
        let doctypes: BTreeMap<String, Value> = entities
            .iter()
            .map(|(code, files)| {
                let text = files.get("doctype.yaml").with_context(|| format!("doctypes/{code}/doctype.yaml is missing"))?;
                Ok((code.clone(), yaml_to_json(text, &format!("doctypes/{code}/doctype.yaml"))?))
            })
            .collect::<Result<_>>()?;
        let existing: HashSet<String> = api
            .get("/entities", "list entities")?
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|row| row["entity_code"].as_str().map(str::to_string))
            .collect();
        let (present, new): (Vec<String>, Vec<String>) = deploy_order(&doctypes).into_iter().partition(|code| existing.contains(code));
        println!("\nEntities ({}): {} new, {} already in the project (each gets a new version)", doctypes.len(), new.len(), present.len());
        if !new.is_empty() {
            println!("  + {}", list_names(&new, 40));
        }
        // Read-only: compare the fields the project has with the ones doctype.yaml lists.
        for code in &present {
            let current = api.get(&format!("/entities/{code}"), &format!("read entity '{code}'"))?;
            let wanted: HashSet<&str> = doctypes[code]["fields"].as_array().into_iter().flatten().filter_map(|f| f["field_code"].as_str()).collect();
            let dropped: Vec<String> = current["fields"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|f| f["field_code"].as_str())
                .filter(|name| !wanted.contains(name))
                .map(str::to_string)
                .collect();
            if !dropped.is_empty() {
                println!("  ! {code}: drops column(s) {} and their data; the real run needs --confirm-drop-columns", dropped.join(", "));
            }
        }
    }
    println!("\nRoles: {role_files} role.yaml. Roles named in permissions.yaml are created or updated by the real run.");

    if skip_functions {
        println!("\nFunctions: skipped (--skip-functions)");
    } else {
        let deployed: HashSet<String> = api
            .get("/compute/functions", "list functions")?
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|row| row["function_key"].as_str().map(str::to_string))
            .collect();
        let (present, new): (Vec<String>, Vec<String>) = scan
            .dirs
            .iter()
            .filter_map(|dir| crate::config::PicusConfig::load_from_dir(dir).ok().map(|config| config.function.id))
            .partition(|id| deployed.contains(id));
        let blocked = if failed_functions.is_empty() { String::new() } else { format!(", {} cannot be built", failed_functions.len()) };
        println!("\nFunctions ({}): {} new, {} already deployed (rebuilt and published again){blocked}", scan.dirs.len(), new.len(), present.len());
        if !new.is_empty() {
            println!("  + {}", list_names(&new, 40));
        }
        if !failed_functions.is_empty() {
            println!("{}", describe_failures(failed_functions));
        }
        print_skipped(scan);
    }

    let automations = json_files(&bundle_dir.join("automations"))?;
    if !automations.is_empty() {
        let records = workflow_records(api).unwrap_or_default();
        let mut claimed = HashSet::new();
        let known = automations
            .iter()
            .filter_map(|path| serde_json::from_str::<Value>(&std::fs::read_to_string(path).ok()?).ok())
            .filter(|row| match automation_target(&records, &claimed, row) {
                Some(id) => claimed.insert(id),
                None => false,
            })
            .count();
        println!("\nAutomations ({}): {} new, {known} already in the project (updated)", automations.len(), automations.len() - known);
    }

    let agents = yaml_files(&bundle_dir.join("ai_agent").join("agents"))?;
    if !agents.is_empty() {
        let existing = existing_agent_handles(api);
        let handles: Vec<String> = agents
            .iter()
            .filter_map(|path| yaml_to_json(&std::fs::read_to_string(path).ok()?, "agent").ok()?["handle"].as_str().map(str::to_string))
            .collect();
        let new: Vec<String> = handles.iter().filter(|h| !existing.contains(*h)).cloned().collect();
        println!("\nAI agents ({}): {} new, {} already present (skipped)", handles.len(), new.len(), handles.len() - new.len());
        if !new.is_empty() {
            println!("  + {}", list_names(&new, 40));
        }
    }
    Ok(())
}

fn json_files(dir: &Path) -> Result<Vec<PathBuf>> {
    sorted_files(dir, "json")
}

fn yaml_files(dir: &Path) -> Result<Vec<PathBuf>> {
    sorted_files(dir, "yaml")
}

fn sorted_files(dir: &Path, extension: &str) -> Result<Vec<PathBuf>> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|ext| ext == extension))
        .collect();
    files.sort();
    Ok(files)
}

/// Record ids of an entity; none when the entity is not defined yet.
fn existing_agent_handles(api: &Api) -> HashSet<String> {
    api.get("/entities/ai_agent/records?limit=1000", "list ai_agent records")
        .ok()
        .and_then(|rows| {
            rows.as_array().map(|rows| rows.iter().filter_map(|row| row["data"]["handle"].as_str().map(str::to_string)).collect())
        })
        .unwrap_or_default()
}

/// `picusbase data restore` — replace entity records from `<dir>/*.sql` dumps
/// (`DELETE FROM entity_*` + `INSERT INTO entity_*`). Entities must be deployed first.
pub fn restore_data(client: &PicusClient, dir: &Path, project_ref: &str) -> Result<()> {
    let mut files = BTreeMap::new();
    for entry in std::fs::read_dir(dir).with_context(|| format!("Failed to read {}", dir.display()))? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "sql") {
            files.insert(format!("data/{}", path.file_name().unwrap().to_string_lossy()), std::fs::read_to_string(&path)?);
        }
    }
    if files.is_empty() {
        bail!("No .sql files in {}", dir.display());
    }
    let api = Api { http: Client::new(), base: client.base_url().trim_end_matches('/').to_string(), project_ref, client };
    println!("Restoring {} file(s) into {project_ref}...", files.len());
    let result = api.post("/data/restore", &json!({ "files": files }), "restore data")?;
    println!("✅ {} statements", result["statements"].as_u64().unwrap_or(0));
    Ok(())
}

struct FunctionScan {
    /// Directories with a `picus.toml`, sorted.
    dirs: Vec<PathBuf>,
    /// Entries of `functions/` that are not functions, with why (e.g. `target (build output)`).
    skipped: Vec<String>,
}

fn scan_functions(dir: &Path) -> Result<FunctionScan> {
    let mut scan = FunctionScan { dirs: Vec::new(), skipped: Vec::new() };
    if !dir.is_dir() {
        return Ok(scan);
    }
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)?.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    for path in entries {
        let name = dir_name(&path);
        if name.starts_with('.') {
            continue;
        }
        if path.join("picus.toml").exists() {
            scan.dirs.push(path);
            continue;
        }
        let why = if !path.is_dir() {
            "not a directory"
        } else if name == "target" {
            "build output"
        } else {
            "no picus.toml"
        };
        scan.skipped.push(format!("{name} ({why})"));
    }
    Ok(scan)
}

fn print_skipped(scan: &FunctionScan) {
    if !scan.skipped.is_empty() {
        println!("  not deployed: {}", scan.skipped.join(", "));
    }
}

/// Checks that need no build: `picus.toml` and the language's own requirements, and Docker for Rust.
fn preflight_functions(dirs: &[PathBuf]) -> Vec<(PathBuf, String)> {
    use crate::language::{adapter_for, detect_language, Language};
    let mut failures = Vec::new();
    let mut needs_docker = false;
    for dir in dirs {
        let check = || -> Result<Language> {
            crate::config::PicusConfig::load_from_dir(dir)?;
            let lang = detect_language(dir)?;
            adapter_for(lang).preflight(dir)?;
            Ok(lang)
        };
        match check() {
            Ok(lang) => needs_docker |= lang == Language::Rust,
            Err(error) => failures.push((dir.clone(), format!("{error:#}"))),
        }
    }
    if needs_docker {
        if let Err(error) = crate::language::require_docker() {
            // Every Rust function fails for the same reason: report it once, against all of them.
            let rust: Vec<&PathBuf> = dirs
                .iter()
                .filter(|dir| !failures.iter().any(|(failed, _)| failed == *dir) && detect_language(dir).is_ok_and(|lang| lang == Language::Rust))
                .collect();
            failures.extend(rust.into_iter().map(|dir| (dir.clone(), format!("{error:#}"))));
        }
    }
    failures
}

/// Deploys each function in order. A failure stops the run unless `keep_going`, in which case it is
/// collected and returned.
fn deploy_functions(
    scan: &FunctionScan,
    dirs: &[PathBuf],
    client: &PicusClient,
    project_ref: &str,
    personal_token: Option<String>,
    keep_going: bool,
    force: bool,
) -> Result<Vec<(PathBuf, String)>> {
    let mut failed = Vec::new();
    if scan.dirs.is_empty() {
        print_skipped(scan);
        return Ok(failed);
    }
    println!("\nFunctions ({}):", scan.dirs.len());
    print_skipped(scan);
    let unchanged = if force { BTreeSet::new() } else { unchanged_functions(client, dirs) };
    if !unchanged.is_empty() {
        let names: Vec<String> = unchanged.iter().map(|dir| dir_name(dir)).collect();
        println!("  = {} unchanged, skipped (--force deploys them): {}", names.len(), names.join(", "));
    }
    for function_dir in dirs.iter().filter(|dir| !unchanged.contains(*dir)) {
        let result = crate::deploy_function_dir(
            function_dir,
            client.base_url(),
            Some(project_ref.to_string()),
            None,
            None,
            None,
            None,
            personal_token.clone(),
        )
        .with_context(|| format!("Failed to deploy function {}", function_dir.display()));
        if let Err(error) = result {
            if !keep_going {
                eprintln!(
                    "\nEntities and roles were already published. Fix the function and run again (deploy schema can be repeated), or use --keep-going to deploy the other functions."
                );
                return Err(error);
            }
            eprintln!("✗ {:#}", error);
            failed.push((function_dir.clone(), format!("{error:#}")));
        }
    }
    Ok(failed)
}

/// (`id`, `workflow_name`) of every `workflow_definition` record, newest first.
fn workflow_records(api: &Api) -> Result<Vec<(String, String)>> {
    const PAGE: usize = 1000;
    let mut records = Vec::new();
    for page in 1.. {
        let rows = api.get(&format!("/entities/workflow_definition/records?limit={PAGE}&page={page}"), "list workflow_definition records")?;
        let rows = rows.as_array().context("list workflow_definition records: not an array")?;
        records.extend(rows.iter().filter_map(|row| {
            Some((row["id"].as_str()?.to_string(), row["data"]["workflow_name"].as_str().unwrap_or_default().to_string()))
        }));
        if rows.len() < PAGE {
            break;
        }
    }
    Ok(records)
}

/// The record an automation file updates: the one with the file's `id`, else the oldest one with its `workflow_name`
/// (the server assigns its own id on create, so the file's id matches only in the project it was exported from).
/// A record already taken by another file is not taken twice.
fn automation_target(records: &[(String, String)], claimed: &HashSet<String>, row: &Value) -> Option<String> {
    let free = |record: &&(String, String)| !claimed.contains(&record.0);
    let id = row["id"].as_str().unwrap_or_default();
    let name = row["workflow_name"].as_str().unwrap_or_default();
    records
        .iter()
        .filter(free)
        .find(|record| record.0 == id)
        .or_else(|| records.iter().rev().filter(free).find(|record| !name.is_empty() && record.1 == name))
        .map(|record| record.0.clone())
}

/// `automations/<id>.json` → `workflow_definition` records, upserted by `id`, else by `workflow_name`.
/// Functions whose source fingerprint equals that of their active version. A server that does not
/// report `active_version` leaves every function to deploy.
fn unchanged_functions(client: &PicusClient, dirs: &[PathBuf]) -> BTreeSet<PathBuf> {
    let published: HashMap<String, String> = client
        .list_compute_functions()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|f| Some((f.function_key, f.active_version?.source_checksum?)))
        .collect();
    if published.is_empty() {
        return BTreeSet::new();
    }
    dirs.iter()
        .filter(|dir| {
            let Ok(config) = crate::config::PicusConfig::load_from_dir(dir) else { return false };
            let Ok(lang) = crate::language::detect_language(dir) else { return false };
            matches!(crate::source_fingerprint(dir, lang), Ok(Some(fingerprint)) if published.get(&config.function.id) == Some(&fingerprint))
        })
        .cloned()
        .collect()
}

fn restore_automations(api: &Api, dir: &Path) -> Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|ext| ext == "json"))
        .collect();
    files.sort();
    if files.is_empty() {
        return Ok(());
    }
    println!("\nAutomations:");
    // A failed listing stops here: treating it as empty would create duplicates.
    let records = workflow_records(api)?;
    let mut claimed = HashSet::new();
    for path in files {
        let row: Value = serde_json::from_str(&std::fs::read_to_string(&path)?).with_context(|| format!("Invalid JSON in {}", path.display()))?;
        let name = row["workflow_name"].as_str().unwrap_or("(unnamed)").to_string();
        let target = automation_target(&records, &claimed, &row);
        let body = json!({ "data": row });
        let Some(id) = target else {
            api.post("/entities/workflow_definition/records", &body, &format!("create automation '{name}'"))?;
            println!("  + {name}");
            continue;
        };
        api.send(
            api.http.patch(api.url(&format!("/entities/workflow_definition/records/{id}"))).json(&body),
            &format!("update automation '{name}'"),
        )?;
        println!("  = {name} ({id})");
        let same_name = records.iter().filter(|record| record.1 == name).count();
        if same_name > 1 {
            println!("    ⚠️  {same_name} records are named '{name}'; only this one was updated, the others still exist and may run too");
        }
        claimed.insert(id);
    }
    Ok(())
}


/// `ai_agent/agents/<handle>.yaml` → `ai_agent` records (created via the API so the
/// `after_create` hook provisions the agent principal). Skips handles that already exist;
/// `parent_handle` resolves to `parent_agent`, parents first.
fn restore_ai_agents(api: &Api, dir: &Path, bound_user_id: Option<&str>) -> Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|ext| ext == "yaml"))
        .collect();
    paths.sort();
    let mut pending: Vec<(String, Value)> = Vec::new();
    for path in &paths {
        let value = yaml_to_json(&std::fs::read_to_string(path)?, &path.display().to_string())?;
        let handle = value["handle"].as_str().with_context(|| format!("{}: missing 'handle'", path.display()))?.to_string();
        pending.push((handle, value));
    }
    if pending.is_empty() {
        return Ok(());
    }
    println!("\nAI agents:");

    let existing = api.send(api.http.get(api.url("/entities/ai_agent/records?limit=1000")), "list ai_agent records")?;
    let mut resolved: HashMap<String, String> = existing
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| Some((row["data"]["handle"].as_str()?.to_string(), row["id"].as_str()?.to_string())))
        .collect();
    pending.retain(|(handle, _)| !resolved.contains_key(handle));
    if pending.is_empty() {
        println!("  (all present)");
        return Ok(());
    }
    let bound_user_id = bound_user_id.context("--bound-user-id is required to create AI agents")?;

    while !pending.is_empty() {
        let before = pending.len();
        let mut waiting = Vec::new();
        for (handle, mut value) in pending {
            let parent = value["parent_handle"].as_str().map(str::to_string);
            if parent.as_ref().is_some_and(|p| !resolved.contains_key(p)) {
                waiting.push((handle, value));
                continue;
            }
            let obj = value.as_object_mut().with_context(|| format!("ai_agent '{handle}' is not a YAML object"))?;
            obj.remove("parent_handle");
            if let Some(parent) = parent {
                obj.insert("parent_agent".to_string(), json!(resolved[&parent]));
            }
            obj.insert("bound_user_id".to_string(), json!(bound_user_id));
            let created = api.post("/entities/ai_agent/records", &json!({ "data": value }), &format!("create ai_agent '{handle}'"))?;
            println!("  + {handle}");
            resolved.insert(handle, created["id"].as_str().unwrap_or_default().to_string());
        }
        pending = waiting;
        if pending.len() == before {
            let handles: Vec<&str> = pending.iter().map(|(h, _)| h.as_str()).collect();
            bail!("Unresolvable parent_handle for: {}", handles.join(", "));
        }
    }
    Ok(())
}
