import assert from "node:assert/strict";
import { once } from "node:events";
import { mkdtemp, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { build } from "esbuild";
import { Miniflare } from "miniflare";
import WebSocket from "ws";

const group = "/group/" + "a".repeat(32);
const legacy = "/" + "a".repeat(24);
const { outputFiles: [bundle] } = await build({
  entryPoints: ["src/index.ts"], bundle: true, format: "esm", write: false,
});

async function peer(origin, route, options) {
  const socket = new WebSocket(new URL(route, origin.replace(/^http/, "ws")), options);
  const queue = [];
  socket.on("message", (data) => queue.push(JSON.parse(data.toString())));
  await once(socket, "open");
  return {
    socket,
    send: (message) => socket.send(JSON.stringify(message)),
    next: async () => {
      if (!queue.length) await once(socket, "message", { signal: AbortSignal.timeout(4000) });
      return queue.shift();
    },
  };
}

async function device(origin, id, role = "client", room = group) {
  return peer(origin, room + "?device_id=" + id + "&role=" + role);
}

test("GroupHub routes, SQLite cards, presence, directed signal and disconnect", { timeout: 30000 }, async () => {
  const persist = await mkdtemp(path.join(os.tmpdir(), "strata-hub-"));
  const start = () => new Miniflare({
    modules: true, script: bundle.text, compatibilityDate: "2026-01-01",
    durableObjects: {
      GROUP_HUB: { className: "GroupHub", useSQLite: true },
      SIGNAL_ROOM: { className: "SignalRoom", useSQLite: true },
    },
    durableObjectsPersist: persist,
  });
  let runtime = start();
  try {
    const origin = (await runtime.ready).href;
    assert.equal((await fetch(new URL(group, origin))).status, 426);
    assert.equal((await fetch(new URL("/group-invalid", origin))).status, 200);
    assert.equal((await fetch(new URL("/group/bad", origin))).status, 400);
    const host = await device(origin, "host", "host");
    assert.deepEqual(await host.next(), { type: "cards", cards: [] });
    const client = await device(origin, "client");
    assert.deepEqual(await client.next(), { type: "cards", cards: [] });
    assert.deepEqual(await host.next(), { type: "presence", device_id: "client", online: true });

    host.send({ type: "upsert_card", device_id: "ignored", ciphertext: "opaque-card" });
    const updated = await client.next();
    assert.equal(updated.type, "card_updated");
    assert.equal(updated.device_id, "host");
    assert.equal(updated.ciphertext, "opaque-card");
    assert.equal(updated.online, true);
    assert.ok(Number.isSafeInteger(updated.updated_at));

    const duplicate = await device(origin, "host", "host");
    const { type, ...card } = updated;
    assert.deepEqual(await duplicate.next(), { type: "cards", cards: [card] });

    const outsider = await device(origin, "host", "host", "/group/" + "b".repeat(32));
    assert.deepEqual(await outsider.next(), { type: "cards", cards: [] });
    client.send({ type: "rtc_signal", target_device_id: "host", session_id: "session1", ciphertext: "opaque-sdp" });
    const forwarded = {
      type: "rtc_signal", device_id: "client", target_device_id: "host",
      session_id: "session1", ciphertext: "opaque-sdp",
    };
    assert.deepEqual(await host.next(), forwarded);
    assert.deepEqual(await duplicate.next(), forwarded);

    duplicate.socket.close();
    await once(duplicate.socket, "close");
    host.socket.terminate();
    assert.deepEqual(await client.next(), { type: "presence", device_id: "host", online: false });

    const oldHost = await peer(origin, legacy, { headers: { "X-Strata-Signal-Role": "host" } });
    const oldClient = await peer(origin, legacy);
    const beacon = { v: 2, ct_b64: "legacy", sig_b64: "signature" };
    oldHost.send(beacon);
    assert.deepEqual(await oldClient.next(), beacon);
    const lateClient = await peer(origin, legacy);
    assert.deepEqual(await lateClient.next(), beacon);
    for (const peer of [client, outsider, oldHost, oldClient, lateClient]) peer.socket.terminate();

    await runtime.dispose();
    runtime = start();
    const restarted = (await runtime.ready).href;
    const observer = await device(restarted, "observer");
    assert.deepEqual(await observer.next(), { type: "cards", cards: [{ ...card, online: false }] });
    const returningHost = await device(restarted, "host", "host");
    assert.deepEqual(await returningHost.next(), { type: "cards", cards: [card] });
    assert.deepEqual(await observer.next(), { type: "presence", device_id: "host", online: true });
    returningHost.send({ type: "remove_card" });
    assert.deepEqual(await observer.next(), { type: "card_removed", device_id: "host" });
    returningHost.socket.close();
    assert.deepEqual(await observer.next(), { type: "presence", device_id: "host", online: false });
    observer.socket.terminate();
  } finally {
    await runtime.dispose();
    await rm(persist, { recursive: true, force: true });
  }
});
