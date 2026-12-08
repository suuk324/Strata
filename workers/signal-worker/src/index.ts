export interface Env {
  SIGNAL_ROOM: DurableObjectNamespace;
  GROUP_HUB: DurableObjectNamespace;
}

const beaconTtlMs = 5 * 60 * 1000;
const retainedKey = "beacon";

interface RetainedBeacon {
  payload: string;
  expiresAt: number;
}

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    const path = new URL(request.url).pathname;
    if (path.startsWith("/group/")) {
      const group = /^\/group\/([0-9a-f]{32})$/.exec(path);
      if (!group) return new Response("Invalid group room", { status: 400 });
      return env.GROUP_HUB.get(env.GROUP_HUB.idFromName(group[1])).fetch(request);
    }
    const roomKey = path.split("/").pop() ?? "";
    if (!/^[0-9a-f]{24}$/.test(roomKey)) {
      return new Response("Strata Signal Worker Ready", { status: 200 });
    }
    const id = env.SIGNAL_ROOM.idFromName(roomKey);
    return env.SIGNAL_ROOM.get(id).fetch(request);
  },
};

export class SignalRoom {
  constructor(private readonly state: DurableObjectState) {}

  async fetch(request: Request): Promise<Response> {
    if (request.headers.get("Upgrade")?.toLowerCase() !== "websocket") {
      return new Response("Expected WebSocket", { status: 426 });
    }
    const [client, server] = Object.values(new WebSocketPair());
    const host = request.headers.get("X-Strata-Signal-Role") === "host";
    this.state.acceptWebSocket(server, [host ? "host" : "client"]);

    if (!host) {
      const retained = await this.state.storage.get<RetainedBeacon>(retainedKey);
      if (retained && retained.expiresAt > Date.now()) server.send(retained.payload);
    }
    return new Response(null, { status: 101, webSocket: client });
  }

  async webSocketMessage(socket: WebSocket, message: string | ArrayBuffer): Promise<void> {
    if (typeof message !== "string" || message.length > 8192) return;
    let envelope: unknown;
    try {
      envelope = JSON.parse(message);
    } catch {
      return;
    }
    if (typeof envelope !== "object" || envelope === null ||
        !("v" in envelope) || envelope.v !== 2 ||
        !("ct_b64" in envelope) || typeof envelope.ct_b64 !== "string" ||
        !("sig_b64" in envelope) || typeof envelope.sig_b64 !== "string") return;

    const host = this.state.getTags(socket).includes("host");
    if (host !== (envelope.sig_b64.length > 0)) return;
    if (host) {
      const expiresAt = Date.now() + beaconTtlMs;
      await this.state.storage.put<RetainedBeacon>(retainedKey, { payload: message, expiresAt });
      if (await this.state.storage.getAlarm() === null) await this.state.storage.setAlarm(expiresAt);
    }

    for (const peer of this.state.getWebSockets(host ? "client" : "host")) {
      if (peer.readyState === WebSocket.OPEN) peer.send(message);
    }
  }

  async alarm(): Promise<void> {
    const retained = await this.state.storage.get<RetainedBeacon>(retainedKey);
    if (retained && retained.expiresAt > Date.now()) {
      await this.state.storage.setAlarm(retained.expiresAt);
    } else {
      await this.state.storage.delete(retainedKey);
    }
  }
}

const identifier = /^[A-Za-z0-9_-]{1,128}$/;
const maxCiphertextLength = 64 * 1024;

function isIdentifier(value: unknown): value is string {
  return typeof value === "string" && identifier.test(value);
}

function isCiphertext(value: unknown): value is string {
  return typeof value === "string" && value.length > 0 && value.length <= maxCiphertextLength;
}

export class GroupHub {
  constructor(private readonly ctx: DurableObjectState) {
    ctx.storage.sql.exec(
      "CREATE TABLE IF NOT EXISTS cards (device_id TEXT PRIMARY KEY, ciphertext TEXT NOT NULL, updated_at INTEGER NOT NULL)",
    );
    ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair("ping", "pong"));
  }

  fetch(request: Request): Response {
    if (request.headers.get("Upgrade")?.toLowerCase() !== "websocket") {
      return new Response("Expected WebSocket", { status: 426 });
    }
    const params = new URL(request.url).searchParams;
    const deviceId = params.get("device_id");
    const role = params.get("role");
    if (!isIdentifier(deviceId) || (role !== "host" && role !== "client")) {
      return new Response("Invalid device_id or role", { status: 400 });
    }

    const wasOnline = this.online(deviceId);
    const [client, server] = Object.values(new WebSocketPair());
    this.ctx.acceptWebSocket(server, [deviceId]);
    const cards = this.ctx.storage.sql
      .exec<{ device_id: string; ciphertext: string; updated_at: number }>(
        "SELECT device_id, ciphertext, updated_at FROM cards ORDER BY device_id",
      )
      .toArray()
      .map((card) => ({ ...card, online: this.online(card.device_id) }));
    server.send(JSON.stringify({ type: "cards", cards }));
    if (!wasOnline) this.presence(deviceId, true, server);
    return new Response(null, { status: 101, webSocket: client });
  }

  webSocketMessage(socket: WebSocket, message: string | ArrayBuffer): void {
    if (typeof message !== "string" || message.length > maxCiphertextLength + 1024) return;
    let parsed: unknown;
    try {
      parsed = JSON.parse(message);
    } catch {
      return;
    }
    if (typeof parsed !== "object" || parsed === null) return;
    const envelope = parsed as Record<string, unknown>;
    const [deviceId] = this.ctx.getTags(socket);
    switch (envelope.type) {
      case "upsert_card": {
        if (!isCiphertext(envelope.ciphertext)) return;
        const updatedAt = Date.now();
        this.ctx.storage.sql.exec(
          "INSERT INTO cards VALUES (?, ?, ?) ON CONFLICT(device_id) DO UPDATE SET ciphertext = excluded.ciphertext, updated_at = excluded.updated_at",
          deviceId, envelope.ciphertext, updatedAt,
        );
        this.send(this.ctx.getWebSockets(), {
          type: "card_updated",
          device_id: deviceId,
          ciphertext: envelope.ciphertext,
          updated_at: updatedAt,
          online: true,
        }, socket);
        break;
      }
      case "remove_card": {
        // The secret-derived room URL is the existing group capability.
        // A missing target preserves the legacy self-removal command.
        const target = envelope.device_id === undefined ? deviceId : envelope.device_id;
        if (!isIdentifier(deviceId) || !isIdentifier(target)) return;
        this.ctx.storage.sql.exec("DELETE FROM cards WHERE device_id = ?", target);
        this.send(this.ctx.getWebSockets(), { type: "card_removed", device_id: target });
        break;
      }
      case "rtc_signal":
        if (!isIdentifier(envelope.target_device_id) || !isIdentifier(envelope.session_id) ||
            !isCiphertext(envelope.ciphertext)) return;
        this.send(this.ctx.getWebSockets(envelope.target_device_id), {
          type: "rtc_signal",
          device_id: deviceId,
          target_device_id: envelope.target_device_id,
          session_id: envelope.session_id,
          ciphertext: envelope.ciphertext,
        });
        break;
    }
  }

  webSocketClose(socket: WebSocket, code: number): void {
    if (code !== 1006) socket.close();
    this.disconnected(socket);
  }

  webSocketError(socket: WebSocket): void {
    socket.close(1011, "WebSocket error");
    this.disconnected(socket);
  }

  private disconnected(socket: WebSocket): void {
    const [deviceId] = this.ctx.getTags(socket);
    if (deviceId && !this.online(deviceId, socket)) this.presence(deviceId, false, socket);
  }

  private online(deviceId: string, except?: WebSocket): boolean {
    return this.ctx.getWebSockets(deviceId)
      .some((socket) => socket !== except && socket.readyState === WebSocket.OPEN);
  }

  private presence(deviceId: string, online: boolean, except: WebSocket): void {
    this.send(this.ctx.getWebSockets(), { type: "presence", device_id: deviceId, online }, except);
  }

  private send(sockets: WebSocket[], event: object, except?: WebSocket): void {
    const payload = JSON.stringify(event);
    for (const socket of sockets) {
      if (socket !== except && socket.readyState === WebSocket.OPEN) socket.send(payload);
    }
  }
}
