// tests/ws_client.mjs
import fs from "node:fs";

// Minimal WebSocket test client for the dashboard socket (Node 22+ global WebSocket).
// Usage: node tests/ws_client.mjs URL [TOKEN] [WAIT_MS]
const [url, token, waitMs] = process.argv.slice(2);
const out = [];
const ws = new WebSocket(url);
let finished = false;
const done = (code) => {
  if (finished) return;
  finished = true;
  console.log(JSON.stringify(out));
  process.exit(code);
};
const timer = setTimeout(() => { try { ws.close(); } catch {} done(0); }, Number(waitMs || 2500));
process.on("SIGTERM", () => { try { ws.close(); } catch {} done(0); });
process.on("SIGINT", () => { try { ws.close(); } catch {} done(0); });

process.stdin.on("data", (data) => {
  if (data.toString().includes("exit")) {
    try { ws.close(); } catch {}
    clearTimeout(timer);
    done(0);
  }
});
process.stdin.on("end", () => {
  try { ws.close(); } catch {}
  clearTimeout(timer);
  done(0);
});

ws.onopen = () => { if (token) ws.send(JSON.stringify({ token })); };
ws.onmessage = (ev) => {
  try { out.push(JSON.parse(ev.data)); } catch { out.push({ raw: String(ev.data) }); }
  if (process.env.WS_READY_FILE) {
    try { fs.writeFileSync(process.env.WS_READY_FILE, "ready"); } catch {}
  }
};
ws.onclose = (ev) => { out.push({ closed: ev.code }); clearTimeout(timer); done(0); };
ws.onerror = () => {};
