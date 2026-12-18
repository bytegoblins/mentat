import init, { Mentat } from "./pkg/mentat_wasm.js";

const SCHEMA = `[{:db/ident :person/name :db/valueType :db.type/string
  :db/cardinality :db.cardinality/one :db/unique :db.unique/identity :db/index true}
 {:db/ident :person/born :db/valueType :db.type/long :db/cardinality :db.cardinality/one}
 {:db/ident :person/mentor :db/valueType :db.type/ref :db/cardinality :db.cardinality/one}
 {:db/ident :film/title :db/valueType :db.type/string :db/cardinality :db.cardinality/one}
 {:db/ident :film/year :db/valueType :db.type/long :db/cardinality :db.cardinality/one}
 {:db/ident :film/rating :db/valueType :db.type/double :db/cardinality :db.cardinality/one}
 {:db/ident :film/genre :db/valueType :db.type/keyword :db/cardinality :db.cardinality/many}
 {:db/ident :film/director :db/valueType :db.type/ref :db/cardinality :db.cardinality/one}
 {:db/ident :film/cast :db/valueType :db.type/ref :db/cardinality :db.cardinality/many}]`;

// Sample data, invented for the demo.
const PEOPLE = `[{:db/id "ada" :person/name "Ada Okafor" :person/born 1961}
 {:db/id "ben" :person/name "Ben Lindqvist" :person/born 1975 :person/mentor "ada"}
 {:db/id "cy" :person/name "Cy Moreau" :person/born 1988 :person/mentor "ben"}
 {:db/id "dee" :person/name "Dee Park" :person/born 1992 :person/mentor "cy"}
 {:db/id "eli" :person/name "Eli Novak" :person/born 1975}
 {:film/title "Salt Road" :film/year 1994 :film/rating 7.5 :film/genre [:drama :road]
  :film/director "ada" :film/cast ["ben" "eli"]}
 {:film/title "Glass Harbour" :film/year 2003 :film/rating 8.1 :film/genre :drama
  :film/director "ada" :film/cast ["cy"]}
 {:film/title "Night Ferry" :film/year 2011 :film/rating 7.5 :film/genre [:thriller :drama]
  :film/director "ben" :film/cast ["cy" "dee"]}
 {:film/title "Low Tide" :film/year 2019 :film/rating 6.9 :film/genre :thriller
  :film/director "cy" :film/cast ["dee" "eli"]}]`;

const NEXT_TX = `[{:person/name "Dee Park" :person/born 1993}
 {:film/title "Paper Moons" :film/year 2024 :film/rating 8.4 :film/genre :drama
  :film/director [:person/name "Dee Park"] :film/cast [[:person/name "Ada Okafor"]]}]`;

const PRESETS = [
  ["Films by year", `[:find ?title ?year
 :where [?f :film/title ?title] [?f :film/year ?year]
 :order ?year]`],
  ["Directors and their films", `[:find ?name ?title
 :where [?f :film/director ?d] [?d :person/name ?name] [?f :film/title ?title]
 :order ?name ?title]`],
  ["Films per genre (aggregate)", `[:find ?genre (count ?f) (avg ?r)
 :where [?f :film/genre ?genre] [?f :film/rating ?r]
 :order ?genre]`],
  ["People who never directed (not)", `[:find [?name ...]
 :where [?p :person/name ?name] (not [_ :film/director ?p])
 :order ?name]`],
  ["Mentor lineage (recursive rule)", `[:find ?student ?ancestor
 :rules [[(lineage ?p ?m) [?p :person/mentor ?m]]
         [(lineage ?p ?m) [?p :person/mentor ?x] (lineage ?x ?m)]]
 :where (lineage ?s ?a) [?s :person/name ?student] [?a :person/name ?ancestor]
 :order ?student ?ancestor]`],
  ["Born in a given year (:in)", `[:find [?name ...]
 :in ?year
 :where [?p :person/born ?year] [?p :person/name ?name]
 :order ?name]`, `{"inputs": [1975]}`],
  ["Pull a film with its cast", `[:find (pull ?f [:film/title :film/year :film/genre
                 {:film/director [:person/name]}
                 {:film/cast [:person/name :person/born]}]) .
 :where [?f :film/title "Night Ferry"]]`],
  ["Dee's birth year, before the next tx (as-of)", `[:find ?born .
 :where [?p :person/name "Dee Park"] [?p :person/born ?born]]`, "ASOF"],
  ["Every datom about Cy (history)", `[:find ?attr ?v ?tx ?added
 :where [?e :person/name "Cy Moreau"] [?e ?a ?v ?tx ?added] [?a :db/ident ?attr]
 :order ?tx ?attr]`],
];

// Saved state: the transactions, replayed in order on load with their
// original instants, so tx ids, entity ids and as-of all come back the same.
const STORE_KEY = "mentat-playground/v1";
const DATA_LABEL = "people and films";

function loadSaved() {
  try {
    const saved = JSON.parse(localStorage.getItem(STORE_KEY));
    return Array.isArray(saved?.txs) ? saved.txs : [];
  } catch {
    return [];
  }
}

/** Returns an error message, or null once saved. */
function save(txs) {
  try {
    localStorage.setItem(STORE_KEY, JSON.stringify({ txs }));
    return null;
  } catch (e) {
    return e?.name === "QuotaExceededError"
      ? "Browser storage is full: this transaction will be lost on reload. Reset to start over."
      : `Could not save to browser storage: ${e?.message ?? e}`;
  }
}

const $ = (id) => document.getElementById(id);
const status = $("status"), msg = $("msg"), bar = $("bar").firstElementChild;
let db, dataTx, saved = [];

async function fetchWithProgress(url) {
  const res = await fetch(url);
  if (!res.ok) throw new Error(`${url}: HTTP ${res.status}`);
  const total = Number(res.headers.get("content-length")) || 0;
  if (!res.body) return new Uint8Array(await res.arrayBuffer());
  const reader = res.body.getReader();
  const chunks = [];
  let got = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    chunks.push(value);
    got += value.length;
    const mb = (got / 1048576).toFixed(1);
    // Compressed responses report the compressed length: cap at 100%.
    if (total) bar.style.width = `${Math.min(100, (100 * got) / total)}%`;
    msg.textContent = `Loading the database… ${mb} MB`;
  }
  const bytes = new Uint8Array(got);
  let at = 0;
  for (const c of chunks) { bytes.set(c, at); at += c.length; }
  return bytes;
}

function cell(v) {
  if (v === null || v === undefined) return "";
  if (typeof v === "object" && !Array.isArray(v) && Object.keys(v).length === 1 && ":db/id" in v)
    return `#${v[":db/id"]}`;
  if (typeof v === "object") return JSON.stringify(v);
  return String(v);
}

/** The column names in `:find`, for table headers. */
function findColumns(q) {
  const m = q.match(/:find([\s\S]*?)(?=:in\b|:where\b|:with\b|:rules\b|:order\b|:limit\b|$)/);
  if (!m) return [];
  const cols = [];
  let depth = 0, cur = "";
  for (const t of m[1].match(/\(|\)|\[|\]|[^\s()[\]]+/g) || []) {
    if (t === "(") { depth++; cur += (cur && !cur.endsWith("(") ? " " : "") + t; continue; }
    if (t === ")") { depth--; cur += t; if (!depth) { cols.push(cur); cur = ""; } continue; }
    if (depth) { cur += (cur.endsWith("(") ? "" : " ") + t; continue; }
    if (t.startsWith("?")) cols.push(t);
  }
  return cols;
}

function table(rows, cols) {
  const t = document.createElement("table");
  const head = t.createTHead().insertRow();
  const width = Math.max(cols.length, ...rows.map((r) => r.length));
  for (let i = 0; i < width; i++) {
    const th = document.createElement("th");
    th.textContent = cols[i] || "";
    head.appendChild(th);
  }
  const body = t.createTBody();
  for (const r of rows) {
    const tr = body.insertRow();
    for (const v of r) {
      const td = tr.insertCell();
      td.textContent = cell(v);
      if (typeof v === "number") td.className = "n";
    }
  }
  const wrap = document.createElement("div");
  wrap.className = "scroll";
  wrap.appendChild(t);
  return wrap;
}

function show(query, json, ms) {
  const out = $("out");
  out.replaceChildren();
  const meta = document.createElement("p");
  meta.className = "meta";
  out.appendChild(meta);
  const cols = findColumns(query);
  let n;
  const pulled = (v) => v && typeof v === "object" && !Array.isArray(v) && !(":db/id" in v && Object.keys(v).length === 1);
  if (Array.isArray(json) && json.every(Array.isArray)) {
    n = json.length;
    out.appendChild(table(json, cols));
  } else if (Array.isArray(json) && !json.some(pulled)) {
    n = json.length;
    // [?x ...] is a column; [?x ?y] a single row.
    out.appendChild(cols.length > 1 ? table([json], cols) : table(json.map((v) => [v]), cols));
  } else {
    n = json === null ? 0 : 1;
    const pre = document.createElement("pre");
    pre.textContent = typeof json === "object" ? JSON.stringify(json, null, 2) : String(json);
    out.appendChild(pre);
  }
  meta.textContent = `${n} result${n === 1 ? "" : "s"} in ${ms.toFixed(1)} ms`;
}

function showError(e) {
  const p = document.createElement("p");
  p.className = "err";
  p.textContent = e instanceof Error ? e.message : String(e);
  $("out").replaceChildren(p);
}

function logTx(report, label) {
  const li = document.createElement("li");
  const b = document.createElement("b");
  b.textContent = `tx ${report.tx_id}`;
  li.append(b, ` · ${label} · +${report.datoms_asserted ?? "?"} / −${report.datoms_retracted ?? "?"} datoms`);
  $("log").prepend(li);
}

function transact(edn, label) {
  const report = JSON.parse(db.transact(edn));
  logTx(report, label);
  saved.push({ edn, label, micros: report.tx_instant_micros });
  const problem = save(saved);
  if (problem) { status.className = "error"; msg.textContent = problem; }
  return report;
}

/** Load the samples into a fresh store. */
function fresh() {
  db = new Mentat();
  saved = [];
  $("log").replaceChildren();
  transact(SCHEMA, "schema");
  dataTx = transact(PEOPLE, DATA_LABEL).tx_id;
}

/** Rebuild the store from `txs`; false (with a fresh store) if one fails. */
function restore(txs) {
  db = new Mentat();
  try {
    for (const t of txs) {
      const report = JSON.parse(db.replay(t.edn, t.micros));
      logTx(report, t.label);
      if (t.label === DATA_LABEL) dataTx = report.tx_id;
    }
    saved = txs;
    return true;
  } catch (e) {
    console.warn("Could not replay the saved transactions:", e);
    db.free();
    fresh();
    return false;
  }
}

function run() {
  const q = $("q").value;
  let opts = $("opts").value.trim();
  const t0 = performance.now();
  try {
    show(q, JSON.parse(db.query(q, opts || undefined)), performance.now() - t0);
  } catch (e) {
    showError(e);
  }
}

function choose(i) {
  const [, q, opts = ""] = PRESETS[i];
  $("q").value = q;
  $("opts").value = opts === "ASOF" ? JSON.stringify({ asOf: dataTx }) : opts;
}

function onCtrlEnter(el, f) {
  el.addEventListener("keydown", (e) => {
    if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) { e.preventDefault(); f(); }
  });
}

async function start() {
  $("preset").innerHTML = PRESETS.map(([name], i) => `<option value="${i}">${name}</option>`).join("");
  $("preset").addEventListener("change", (e) => { choose(Number(e.target.value)); run(); });
  $("tx").value = NEXT_TX;
  choose(0);
  let ready;
  try {
    const bytes = await fetchWithProgress(new URL("./pkg/mentat_wasm_bg.wasm", import.meta.url));
    msg.textContent = "Starting…";
    await init({ module_or_path: bytes });
    const txs = loadSaved();
    if (!txs.length) {
      fresh();
      ready = "Ready. The sample schema, people and films are loaded.";
    } else if (restore(txs)) {
      const n = txs.length;
      ready = `Ready. Restored ${n} transaction${n === 1 ? "" : "s"} from this browser's storage.`;
    } else {
      ready = "The saved transactions could not be replayed, so the samples were loaded instead.";
    }
  } catch (e) {
    status.className = "error";
    msg.textContent = `Could not start: ${e instanceof Error ? e.message : e}`;
    return;
  }
  status.className = "ready";
  msg.textContent = ready;
  $("txgo").disabled = $("qgo").disabled = $("reset").disabled = false;
  $("reset").addEventListener("click", () => {
    if (!confirm("Delete your saved transactions and start again from the samples?")) return;
    localStorage.removeItem(STORE_KEY);
    db.free();
    fresh();
    status.className = "ready";
    msg.textContent = "Reset. The sample schema, people and films are loaded.";
    run();
  });
  $("qgo").addEventListener("click", run);
  $("txgo").addEventListener("click", () => {
    try {
      transact($("tx").value, "yours");
      run();
    } catch (e) {
      showError(e);
    }
  });
  onCtrlEnter($("q"), run);
  onCtrlEnter($("opts"), run);
  onCtrlEnter($("tx"), () => $("txgo").click());
  run();
}

start();
