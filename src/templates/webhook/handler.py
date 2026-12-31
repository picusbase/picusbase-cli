import hmac
import uuid

# Change these two to what the service documents.
SIGNATURE_HEADER = "x-signature"


def event_id(event):
    return event.get("id") if isinstance(event, dict) else None


def answer(status, body):
    return {"status": status, "headers": {}, "body": body}


def handle(request, context):
    # The signature covers the bytes that were sent, so it is checked on rawBody and never on the parsed body.
    try:
        text = request["rawBody"].decode("utf-8")
    except UnicodeDecodeError:
        return answer(400, {"error": "body is not UTF-8"})
    expected = context["secret"].sign("WEBHOOK_SECRET", text)
    received = str(request["headers"].get(SIGNATURE_HEADER, "")).lower()
    if not hmac.compare_digest(received.encode(), expected.encode()):
        return answer(401, {"error": "invalid signature"})

    event = event_id(request["body"])
    if not isinstance(event, (str, int)):
        return answer(400, {"error": "event has no id"})

    # Services send an event again when they get no answer in time. event_id is unique: the second insert fails.
    try:
        context["db"].execute_write(
            "INSERT INTO entity_webhook_event (id, tenant_id, event_id, payload) VALUES (UUID_TO_BIN(?), ?, ?, ?)",
            [str(uuid.uuid4()), context["projectRef"], str(event), text],
        )
    except RuntimeError as error:
        if "duplicate entry" not in str(error).lower():
            raise
        return answer(200, {"ok": True, "already": True})
    return answer(200, {"ok": True})
