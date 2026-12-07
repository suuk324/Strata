export interface Env {
  SIGNAL_ROOM: DurableObjectNamespace;
}

const beaconTtlMs = 5 * 60 * 1000;
const retainedKey = "beacon";

interface RetainedBeacon {
  payload: string;
  expiresAt: number;
}

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    const roomKey = new URL(request.url).pathname.split("/").pop() ?? "";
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
