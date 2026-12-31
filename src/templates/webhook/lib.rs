use picusbase_function_sdk::{host, Error, ExecutionContext, HttpHandler, HttpRequest, HttpResponse};
use serde_json::{json, Value};
use std::collections::HashMap;

// Change these two to what the service documents.
const SIGNATURE_HEADER: &str = "x-signature";

fn event_id(event: &Value) -> Option<String> {
    match &event["id"] {
        Value::String(id) => Some(id.clone()),
        Value::Number(id) => Some(id.to_string()),
        _ => None,
    }
}

fn answer(status: u16, body: Value) -> Result<HttpResponse, Error> {
    Ok(HttpResponse { status, headers: HashMap::new(), body })
}

fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |all, (x, y)| all | (x ^ y)) == 0
}

pub struct {{STRUCT_NAME}};

impl HttpHandler for {{STRUCT_NAME}} {
    fn handle(req: HttpRequest, ctx: ExecutionContext) -> Result<HttpResponse, Error> {
        // The signature covers the bytes that were sent, so it is checked on raw_body and never on the parsed body.
        let Ok(text) = String::from_utf8(req.raw_body_bytes()?) else {
            return answer(400, json!({ "error": "body is not UTF-8" }));
        };
        let expected = host::secret_sign("WEBHOOK_SECRET", &text, "hmac-sha256", "hex")?;
        let received = req.headers.get(SIGNATURE_HEADER).map(|v| v.to_lowercase()).unwrap_or_default();
        if !same(received.as_bytes(), expected.as_bytes()) {
            return answer(401, json!({ "error": "invalid signature" }));
        }

        let Some(id) = req.body.as_ref().and_then(event_id) else {
            return answer(400, json!({ "error": "event has no id" }));
        };

        // Services send an event again when they get no answer in time. event_id is unique: the second insert fails.
        let written = host::execute_write(
            "INSERT INTO entity_webhook_event (id, tenant_id, event_id, payload) VALUES (UUID_TO_BIN(UUID()), ?, ?, ?)",
            &[json!(ctx.project_ref), json!(id), json!(text)],
        );
        match written {
            Ok(_) => answer(200, json!({ "ok": true })),
            Err(e) if e.message.to_lowercase().contains("duplicate entry") => answer(200, json!({ "ok": true, "already": true })),
            Err(e) => Err(e),
        }
    }
}
