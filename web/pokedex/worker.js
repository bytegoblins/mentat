// Mentat in a Web Worker, so loading the Pokédex (one large transaction) and
// long queries don't freeze the page. Messages in: {id, type, ...}; out:
// {id, ok, result} or {id, ok: false, error}, plus {type: "progress", text}.
import init, { Mentat } from "../pkg/mentat_wasm.js";

let db;

function progress(text, fraction) {
  postMessage({ type: "progress", text, fraction });
}

async function fetchText(url, label) {
  const res = await fetch(url);
  if (!res.ok) throw new Error(`${url}: HTTP ${res.status}`);
  return res.text().then((t) => (progress(`${label} downloaded`), t));
}

async function fetchBytes(url, label) {
  const res = await fetch(url);
  if (!res.ok) throw new Error(`${url}: HTTP ${res.status}`);
  const total = Number(res.headers.get("content-length")) || 0;
  const reader = res.body.getReader();
  const chunks = [];
  let got = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    chunks.push(value);
    got += value.length;
    progress(`Downloading ${label}… ${(got / 1048576).toFixed(1)} MB`, total ? Math.min(1, got / total) : undefined);
  }
  const bytes = new Uint8Array(got);
  let at = 0;
  for (const c of chunks) { bytes.set(c, at); at += c.length; }
  return bytes;
}

const handlers = {
  // Load the engine and the Pokédex, then replay the user's saved transactions.
  async load({ saved }) {
    const wasm = await fetchBytes(new URL("../pkg/mentat_wasm_bg.wasm", import.meta.url), "the engine");
    await init({ module_or_path: wasm });
    const [schema, data] = await Promise.all([
      fetchText(new URL("./data/schema.edn", import.meta.url), "Schema"),
      fetchText(new URL("./data/data.edn", import.meta.url), "Pokédex data"),
    ]);
    db = new Mentat();
    progress("Transacting the schema…");
    db.transact(schema);
    progress("Transacting the Pokédex (about 74,000 datoms)…");
    const t0 = performance.now();
    const report = JSON.parse(db.transact(data));
    const loadMs = performance.now() - t0;
    const replayed = [];
    for (const t of saved) {
      try {
        replayed.push({ ...t, report: JSON.parse(db.replay(t.edn, t.micros)) });
      } catch (e) {
        return { report, loadMs, replayed, replayError: String(e?.message ?? e) };
      }
    }
    return { report, loadMs, replayed };
  },
  query({ q, opts }) {
    const t0 = performance.now();
    const result = JSON.parse(db.query(q, opts || undefined));
    return { result, ms: performance.now() - t0 };
  },
  transact({ edn }) {
    return JSON.parse(db.transact(edn));
  },
};

onmessage = async (e) => {
  const { id, type, ...args } = e.data;
  try {
    postMessage({ id, ok: true, result: await handlers[type](args) });
  } catch (err) {
    postMessage({ id, ok: false, error: err instanceof Error ? err.message : String(err) });
  }
};
