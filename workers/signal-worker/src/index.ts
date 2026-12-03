// LumaDesk 2.0 Zero-Cost Cloudflare Workers + Durable Objects Signaling Relay
// Zero-knowledge: relays ONLY opaque AES-256-GCM + Ed25519 ciphertext envelopes with 5-minute TTL.

export interface Env {
  SIGNAL_ROOM: DurableObjectNamespace;
}

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    const url = new URL(request.url);
    const roomKey = url.pathname.replace(/^\/+/, "");
    if (!roomKey || roomKey.length < 16 || roomKey.length > 96) {
      return new Response("LumaDesk Signal Worker Ready", { status: 200 });
    }
    const id = env.SIGNAL_ROOM.idFromName(roomKey);
    const stub = env.SIGNAL_ROOM.get(id);
    return stub.fetch(request);
  },
};

export class SignalRoom {
  private sockets = new Set<WebSocket>();
  private latestBeacon: { payload: string; expiresAt: number } | null = null;

  async fetch(request: Request): Promise<Response> {
    if (request.headers.get("Upgrade") !== "websocket") {
      return new Response("Expected WebSocket", { status: 426 });
    }
    const pair = new WebSocketPair();
    const [client, server] = Object.values(pair);
    server.accept();
    this.sockets.add(server);

    // Deliver fresh retained encrypted beacon (< 5 min TTL) immediately to newly joined peer
    if (this.latestBeacon && Date.now() < this.latestBeacon.expiresAt) {
      server.send(this.latestBeacon.payload);
    }

    server.addEventListener("message", (ev) => {
      if (typeof ev.data !== "string" || ev.data.length > 8192) return;
      this.latestBeacon = { payload: ev.data, expiresAt: Date.now() + 5 * 60 * 1000 };
      for (const peer of this.sockets) {
        if (peer !== server) {
          try {
            peer.send(ev.data);
          } catch {
            this.sockets.delete(peer);
          }
        }
      }
    });

    server.addEventListener("close", () => this.sockets.delete(server));
    server.addEventListener("error", () => this.sockets.delete(server));

    return new Response(null, { status: 101, webSocket: client });
  }
}
