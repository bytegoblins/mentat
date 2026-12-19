// The Pokédex playground: mentat (in worker.js) with a Pokédex baked in.

// [title, what it shows, query, options]. "ASOF" means: as of the Pokédex load.
const PRESETS = [
  ["Pikachu, pulled", "pull: an entity and the entities it points to, as a tree",
`[:find (pull ?p [:pokemon/name :pokemon/height-m :pokemon/weight-kg :pokemon/capture-rate
                 {:pokemon/generation [:generations/name]}
                 {:pokemon/evolves-from [:pokemon/name]}]) .
 :where [?p :pokemon/identifier "pikachu"]]`],
  ["Charizard's types", "a join through a link entity (pokemon-types)",
`[:find ?slot ?type
 :where [?p :pokemon/name "Charizard"]
        [?pt :pokemon-types/pokemon ?p]
        [?pt :pokemon-types/slot ?slot]
        [?pt :pokemon-types/type ?t]
        [?t :types/name ?type]
 :order ?slot]`],
  ["Mewtwo's base stats", "values from linked entities, ordered by another attribute",
`[:find ?stat ?base
 :where [?p :pokemon/name "Mewtwo"]
        [?s :pokemon-stats/pokemon ?p]
        [?s :pokemon-stats/stat ?st]
        [?st :stats/id ?order]
        [?st :stats/name ?stat]
        [?s :pokemon-stats/base-value ?base]
 :order ?order]`],
  ["Everything Eevee becomes", "a ref followed backwards: who evolves from Eevee?",
`[:find [?name ...]
 :where [?eevee :pokemon/name "Eevee"]
        [?p :pokemon/evolves-from ?eevee]
        [?p :pokemon/name ?name]
 :order ?name]`],
  ["Poliwag's whole family tree", "a recursive rule: evolutions of evolutions, any depth",
`[:find ?from ?to
 :rules [[(later ?a ?b) [?b :pokemon/evolves-from ?a]]
         [(later ?a ?c) [?b :pokemon/evolves-from ?a] (later ?b ?c)]]
 :where [?start :pokemon/name "Poliwag"]
        (later ?start ?p)
        [?p :pokemon/evolves-from ?f]
        [?f :pokemon/name ?from]
        [?p :pokemon/name ?to]
 :order ?from ?to]`],
  ["Speed demons", "a predicate on numbers, sorted descending",
`[:find ?name ?speed
 :where [?st :stats/identifier "speed"]
        [?s :pokemon-stats/stat ?st]
        [?s :pokemon-stats/base-value ?speed]
        [(>= ?speed 150)]
        [?s :pokemon-stats/pokemon ?p]
        [?p :pokemon/name ?name]
 :order (desc ?speed) ?name]`],
  ["The ten heaviest", ":order with :limit",
`[:find ?name ?kg
 :where [?p :pokemon/name ?name]
        [?p :pokemon/weight-kg ?kg]
 :order (desc ?kg) ?name
 :limit 10]`],
  ["Legendaries per generation", "count, grouped by generation",
`[:find ?gen (count ?p)
 :where [?p :pokemon/is-legendary true]
        [?p :pokemon/generation ?g]
        [?g :generations/id ?order]
        [?g :generations/name ?gen]
 :order ?order]`],
  ["What beats Dragon?", "the type chart: attacks that are super effective (2×)",
`[:find [?attacker ...]
 :where [?d :types/identifier "dragon"]
        [?x :type-effectiveness/defense-type ?d]
        [?x :type-effectiveness/multiplier 2.0]
        [?x :type-effectiveness/attack-type ?a]
        [?a :types/name ?attacker]
 :order ?attacker]`],
  ["Charizard's 4× weakness", "one attack type super effective against both of its types",
`[:find [?attacker ...]
 :where [?p :pokemon/name "Charizard"]
        [?t1 :pokemon-types/pokemon ?p] [?t1 :pokemon-types/slot 1] [?t1 :pokemon-types/type ?d1]
        [?t2 :pokemon-types/pokemon ?p] [?t2 :pokemon-types/slot 2] [?t2 :pokemon-types/type ?d2]
        [?x1 :type-effectiveness/defense-type ?d1] [?x1 :type-effectiveness/multiplier 2.0]
        [?x1 :type-effectiveness/attack-type ?a]
        [?x2 :type-effectiveness/defense-type ?d2] [?x2 :type-effectiveness/multiplier 2.0]
        [?x2 :type-effectiveness/attack-type ?a]
        [?a :types/name ?attacker]]`],
  ["Pure Dragon types", "not-join: Dragon-type Pokémon with no second type",
`[:find [?name ...]
 :where [?dragon :types/identifier "dragon"]
        [?pt :pokemon-types/type ?dragon]
        [?pt :pokemon-types/pokemon ?p]
        (not-join [?p] [?other :pokemon-types/pokemon ?p] [?other :pokemon-types/slot 2])
        [?p :pokemon/name ?name]
 :order ?name]`],
  ["Hidden-ability shape-shifters", "ground: match any of a list of values",
`[:find ?ability ?name
 :where [(ground ["protean" "libero" "wonder-guard"]) [?id ...]]
        [?a :abilities/identifier ?id]
        [?a :abilities/name ?ability]
        [?pa :pokemon-abilities/ability ?a]
        [?pa :pokemon-abilities/is-hidden true]
        [?pa :pokemon-abilities/pokemon ?p]
        [?p :pokemon/name ?name]
 :order ?ability ?name]`],
  ["Strongest move of each type", "max, grouped by type",
`[:find ?type (max ?power)
 :where [?m :moves/power ?power]
        [?m :moves/type ?t]
        [?t :types/name ?type]
 :order ?type]`],
  ["Big Electric moves", "get-else: a default (0) for moves with no accuracy, which never miss",
`[:find ?move ?power ?accuracy
 :where [?t :types/identifier "electric"]
        [?m :moves/type ?t]
        [?m :moves/name ?move]
        [?m :moves/power ?power]
        [(>= ?power 100)]
        [(get-else $ ?m :moves/accuracy 0) ?accuracy]
 :order (desc ?power) ?move]`],
  ["Babies and what they grow into", "a boolean attribute and a reverse ref",
`[:find ?baby ?grown
 :where [?b :pokemon/is-baby true]
        [?b :pokemon/name ?baby]
        [?g :pokemon/evolves-from ?b]
        [?g :pokemon/name ?grown]
 :order ?baby ?grown]`],
  ["Gen I Pokémon of a type (:in)", "an input: change \"ghost\" in Options",
`[:find [?name ...]
 :in ?type
 :where [?t :types/identifier ?type]
        [?pt :pokemon-types/type ?t]
        [?pt :pokemon-types/pokemon ?p]
        [?p :pokemon/generation ?g]
        [?g :generations/id 1]
        [?p :pokemon/name ?name]
 :order ?name]`, `{"inputs": ["ghost"]}`],
  ["Names ending in -chu", "a string predicate",
`[:find [?name ...]
 :where [?p :pokemon/name ?name]
        [(ends-with? ?name "chu")]
 :order ?name]`],
  ["What Dragonair evolves into", "transact Datalogon on the left, then run this again",
`[:find [?name ...]
 :where [?d :pokemon/name "Dragonair"]
        [?p :pokemon/evolves-from ?d]
        [?p :pokemon/name ?name]
 :order ?name]`],
  ["…as of the original Pokédex", "as-of: the same query against the database before your transactions",
`[:find [?name ...]
 :where [?d :pokemon/name "Dragonair"]
        [?p :pokemon/evolves-from ?d]
        [?p :pokemon/name ?name]
 :order ?name]`, "ASOF"],
  ["The attributes", "the schema is data too",
`[:find ?attribute ?type
 :where [?e :db/ident ?attribute]
        [?e :db/valueType ?t]
        [?t :db/ident ?type]
        (not [(starts-with? ?attribute "db")])
 :order ?attribute]`],
];

const SAMPLE_TX = `[{:db/id "d"
  :pokemon/id 10001
  :pokemon/identifier "datalogon"
  :pokemon/name "Datalogon"
  :pokemon/generation (lookup-ref :generations/identifier "generation-ix")
  :pokemon/evolves-from (lookup-ref :pokemon/identifier "dragonair")
  :pokemon/height-m 2.4
  :pokemon/weight-kg 42.0
  :pokemon/is-baby false
  :pokemon/is-legendary false
  :pokemon/is-mythical false}
 {:pokemon-types/row-id 100001 :pokemon-types/pokemon "d" :pokemon-types/slot 1
  :pokemon-types/type (lookup-ref :types/identifier "dragon")}
 {:pokemon-types/row-id 100002 :pokemon-types/pokemon "d" :pokemon-types/slot 2
  :pokemon-types/type (lookup-ref :types/identifier "psychic")}]`;

// The user's transactions, replayed after the Pokédex on each visit.
const STORE_KEY = "mentat-pokedex/v1";
const $ = (id) => document.getElementById(id);
const status = $("status"), msg = $("msg"), bar = $("bar").firstElementChild;
let dataTx, saved = [], busy = false;

// ---------------------------------------------------------------- worker RPC

let worker, nextId = 0;
const pending = new Map();

function startWorker() {
  worker = new Worker(new URL("./worker.js", import.meta.url), { type: "module" });
  worker.onmessage = (e) => {
    const m = e.data;
    if (m.type === "progress") {
      msg.textContent = m.text;
      if (m.fraction !== undefined) bar.style.width = `${100 * m.fraction}%`;
      return;
    }
    const p = pending.get(m.id);
    pending.delete(m.id);
    m.ok ? p.resolve(m.result) : p.reject(new Error(m.error));
  };
  worker.onerror = (e) => {
    status.className = "error";
    msg.textContent = `The engine stopped: ${e.message || "see the browser console"}`;
  };
}

function call(type, args = {}) {
  return new Promise((resolve, reject) => {
    const id = nextId++;
    pending.set(id, { resolve, reject });
    worker.postMessage({ id, type, ...args });
  });
}

// ---------------------------------------------------------------- results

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

// ---------------------------------------------------------------- actions

function logTx(report, label) {
  const li = document.createElement("li");
  const b = document.createElement("b");
  b.textContent = `tx ${report.tx_id}`;
  li.append(b, ` · ${label} · +${report.datoms_asserted ?? "?"} / −${report.datoms_retracted ?? "?"} datoms`);
  $("log").prepend(li);
}

let again = false;

async function run() {
  if (busy) { again = true; return; }  // run the latest query when this one finishes
  busy = true;
  $("qgo").disabled = true;
  try {
    const q = $("q").value;
    const { result, ms } = await call("query", { q, opts: $("opts").value.trim() });
    show(q, result, ms);
  } catch (e) {
    showError(e);
  } finally {
    busy = false;
    $("qgo").disabled = false;
    if (again) { again = false; run(); }
  }
}

async function transact() {
  try {
    const edn = $("tx").value;
    const report = await call("transact", { edn });
    logTx(report, "yours");
    saved.push({ edn, label: "yours", micros: report.tx_instant_micros });
    try {
      localStorage.setItem(STORE_KEY, JSON.stringify({ txs: saved }));
    } catch {
      msg.textContent = "Could not save to browser storage: this transaction will be lost on reload.";
    }
    $("txstatus").textContent = `Transacted: tx ${report.tx_id}, ${report.datoms_asserted} datoms.`;
  } catch (e) {
    $("txstatus").textContent = e instanceof Error ? e.message : String(e);
  }
}

function choose(i) {
  const [, , q, opts = ""] = PRESETS[i];
  $("q").value = q;
  $("opts").value = opts === "ASOF" ? JSON.stringify({ asOf: dataTx }) : opts;
  // Fit the editor to the example (within limits).
  const ta = $("q");
  ta.style.height = "auto";
  ta.style.height = `${Math.min(Math.max(ta.scrollHeight + 4, 160), 560)}px`;
  for (const b of $("presets").querySelectorAll("button")) b.setAttribute("aria-pressed", String(b.dataset.i == i));
}

function onCtrlEnter(el, f) {
  el.addEventListener("keydown", (e) => {
    if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) { e.preventDefault(); f(); }
  });
}

async function showSchema() {
  const { result } = await call("query", {
    q: `[:find ?a ?type ?card :where [?e :db/ident ?a] [?e :db/valueType ?t] [?t :db/ident ?type]
         [?e :db/cardinality ?c] [?c :db/ident ?card]]`,
  });
  const byNs = new Map();
  for (const [a, type, card] of result) {
    const [ns, name] = a.slice(1).split("/");
    if (ns === "db" || ns.startsWith("db.")) continue;
    if (!byNs.has(ns)) byNs.set(ns, []);
    byNs.get(ns).push([name, type.split("/")[1] + (card.endsWith("many") ? ", many" : "")]);
  }
  const root = $("schema");
  root.replaceChildren();
  for (const ns of [...byNs.keys()].sort()) {
    const d = document.createElement("details");
    const s = document.createElement("summary");
    s.textContent = `:${ns}/`;
    d.appendChild(s);
    const ul = document.createElement("ul");
    for (const [name, type] of byNs.get(ns).sort()) {
      const li = document.createElement("li");
      const code = document.createElement("code");
      code.textContent = `:${ns}/${name}`;
      li.append(code, ` ${type}`);
      ul.appendChild(li);
    }
    d.appendChild(ul);
    root.appendChild(d);
  }
}

async function start() {
  const list = $("presets");
  PRESETS.forEach(([title, what], i) => {
    const b = document.createElement("button");
    b.type = "button";
    b.dataset.i = i;
    b.className = "preset";
    const t = document.createElement("b");
    t.textContent = title;
    const w = document.createElement("span");
    w.textContent = what;
    b.append(t, w);
    b.addEventListener("click", () => { choose(i); run(); });
    list.appendChild(b);
  });
  $("tx").value = SAMPLE_TX;
  choose(0);

  try {
    saved = JSON.parse(localStorage.getItem(STORE_KEY))?.txs ?? [];
  } catch {
    saved = [];
  }
  startWorker();
  let loaded;
  try {
    loaded = await call("load", { saved });
  } catch (e) {
    status.className = "error";
    msg.textContent = `Could not start: ${e.message}`;
    if (/data\/.*HTTP 404/.test(e.message)) {
      msg.textContent += ". Build the data first: web/pokedex/build-data.sh";
    }
    return;
  }
  dataTx = loaded.report.tx_id;
  logTx(loaded.report, "the Pokédex");
  for (const t of loaded.replayed) logTx(t.report, t.label);
  saved = loaded.replayed.map(({ report, ...t }) => t);
  status.className = "ready";
  msg.textContent = `Ready: ${loaded.report.datoms_asserted.toLocaleString()} datoms loaded in ` +
    `${(loaded.loadMs / 1000).toFixed(1)} s` +
    (saved.length ? `, plus your ${saved.length} saved transaction${saved.length === 1 ? "" : "s"}.` : ".") +
    (loaded.replayError ? ` (A saved transaction failed to replay: ${loaded.replayError})` : "");
  $("qgo").disabled = $("txgo").disabled = $("reset").disabled = false;
  $("qgo").addEventListener("click", run);
  $("txgo").addEventListener("click", transact);
  $("reset").addEventListener("click", () => {
    if (!confirm("Forget your transactions and reload the original Pokédex?")) return;
    localStorage.removeItem(STORE_KEY);
    location.reload();
  });
  onCtrlEnter($("q"), run);
  onCtrlEnter($("opts"), run);
  onCtrlEnter($("tx"), transact);
  showSchema().catch((e) => console.warn("schema:", e));
  run();
}

start();
