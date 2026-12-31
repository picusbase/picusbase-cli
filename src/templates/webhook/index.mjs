import { randomUUID, timingSafeEqual } from "node:crypto";

// Change these two to what the service documents.
const SIGNATURE_HEADER = "x-signature";
const eventId = (event) => event?.id;

const answer = (status, body) => ({ status, headers: { "content-type": "application/json" }, body });

export default async function handler(request, context) {
  // The signature covers the bytes that were sent, so it is checked on rawBody and never on the parsed body.
  const text = request.rawBody.toString("utf8");
  const expected = Buffer.from(await context.secret.sign("WEBHOOK_SECRET", text));
  const received = Buffer.from(String(request.headers[SIGNATURE_HEADER] ?? "").toLowerCase());
  if (received.length !== expected.length || !timingSafeEqual(received, expected)) {
    return answer(401, { error: "invalid signature" });
  }

  const id = eventId(request.body);
  if (typeof id !== "string" && typeof id !== "number") {
    return answer(400, { error: "event has no id" });
  }

  // Services send an event again when they get no answer in time. event_id is unique: the second insert fails.
  try {
    await context.db.executeWrite(
      "INSERT INTO entity_webhook_event (id, tenant_id, event_id, payload) VALUES (UUID_TO_BIN(?), ?, ?, ?)",
      [randomUUID(), context.projectRef, String(id), text],
    );
  } catch (error) {
    if (!/duplicate entry/i.test(String(error))) throw error;
    return answer(200, { ok: true, already: true });
  }
  return answer(200, { ok: true });
}
