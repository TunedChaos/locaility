// Minimal WebSocket test client for the dashboard socket (Node 22+ global WebSocket).
// Usage: node tests/ws_client.mjs URL [TOKEN] [WAIT_MS]
const [url, token, waitMs] = process.argv.slice(2);
const out = [];
const ws = new WebSocket(url);
const done = (code) => { console.log(JSON.stringify(out)); process.exit(code); };
const timer = setTimeout(() => { try { ws.close(); } catch {} done(0); }, Number(waitMs || 2500));
ws.onopen = () => { if (token) ws.send(JSON.stringify({ token })); };
ws.onmessage = (ev) => {
  try { out.push(JSON.parse(ev.data)); } catch { out.push({ raw: String(ev.data) }); }
};
ws.onclose = (ev) => { out.push({ closed: ev.code }); clearTimeout(timer); done(0); };
ws.onerror = () => {};
