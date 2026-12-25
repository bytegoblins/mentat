// The engine in a Web Worker, so that loading and long questions don't freeze the page. Messages
// in: {id, type, ...}; out: {id, ok, result} or {id, ok: false, error}, and {type: "progress"}.
import init, { Datalog } from "./pkg/mentat_wasm.js";

let db;

function progress(text, fraction) {
  postMessage({ type: "progress", text, fraction });
}

async function get(url) {
  const res = await fetch(url);
  if (!res.ok) throw new Error(`${url}: HTTP ${res.status}`);
  return res;
}

async function bytes(url, label) {
  const res = await get(url);
  const total = Number(res.headers.get("content-length")) || 0;
  const reader = res.body.getReader();
  const chunks = [];
  let got = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    chunks.push(value);
    got += value.length;
    // A compressed answer has the compressed length.
    progress(`Downloading ${label}… ${(got / 1048576).toFixed(1)} MB`, total ? Math.min(1, got / total) : undefined);
  }
  return new Blob(chunks).arrayBuffer();
}

function run({ program, values = "", at }) {
  const t0 = performance.now();
  const result = JSON.parse(db.run(program, values, at));
  return { ...result, ms: performance.now() - t0 };
}

const handlers = {
  // Start with `data`, a program or the address of one, and then run what was kept. All of them
  // with the times they had, so that `as of` finds the same.
  async load({ data, url, at, kept }) {
    const engine = await bytes(new URL("./pkg/mentat_wasm_bg.wasm", import.meta.url), "the engine");
    await init({ module_or_path: engine });
    const program = url ? await (await get(url)).text() : data;
    db?.free();
    db = new Datalog();
    progress("Loading the data…");
    const first = run({ program, at });
    if (first.error) throw new Error(`the data, line ${first.error.line}: ${first.error.message}`);
    const again = [];
    for (const k of kept) {
      const result = run(k);
      if (result.error) return { first, again, failed: result.error.message };
      again.push(result);
    }
    return { first, again };
  },
  run,
  source: () => JSON.parse(db.source()),
};

onmessage = async (e) => {
  const { id, type, ...args } = e.data;
  try {
    postMessage({ id, ok: true, result: await handlers[type](args) });
  } catch (err) {
    postMessage({ id, ok: false, error: err instanceof Error ? err.message : String(err) });
  }
};
