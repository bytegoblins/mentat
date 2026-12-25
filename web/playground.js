// What both pages do: an editor for programs, answers, examples, and what the database holds. The
// engine runs in worker.js.

const $ = (id) => document.getElementById(id);
const PLAIN = 500;

function el(tag, text, className) {
  const e = document.createElement(tag);
  if (text !== undefined) e.textContent = text;
  if (className) e.className = className;
  return e;
}

function count(n, one) {
  return `${n.toLocaleString("en")} ${one}${n === 1 ? "" : "s"}`;
}

// ---------------------------------------------------------------- the engine

class Engine {
  #worker;
  #next = 0;
  #waiting = new Map();

  constructor(onProgress) {
    this.onProgress = onProgress;
  }

  start() {
    this.#worker = new Worker(new URL("./worker.js", import.meta.url), { type: "module" });
    this.#worker.onmessage = ({ data: m }) => {
      if (m.type === "progress") return this.onProgress(m.text, m.fraction);
      const waits = this.#waiting.get(m.id);
      this.#waiting.delete(m.id);
      if (m.ok) waits.resolve(m.result);
      else waits.reject(new Error(m.error));
    };
    this.#worker.onerror = (e) => this.stop(`the engine stopped: ${e.message || "see the console"}`);
  }

  stop(why) {
    this.#worker.terminate();
    for (const waits of this.#waiting.values()) waits.reject(new Error(why));
    this.#waiting.clear();
  }

  call(type, args = {}) {
    return new Promise((resolve, reject) => {
      const id = this.#next++;
      this.#waiting.set(id, { resolve, reject });
      this.#worker.postMessage({ id, type, ...args });
    });
  }
}

// ---------------------------------------------------------------- answers

function cell(v, type) {
  if (v === null) return el("td", "null", "null");
  // 5.0 is a real, and JavaScript would show it as 5.
  const whole = type === "real" && Number.isInteger(v) && Math.abs(v) < 1e15;
  const td = el("td", whole ? v.toFixed(1) : String(v));
  if (type === "int" || type === "real") td.className = "n";
  return td;
}

function table({ columns, types, rows }) {
  const t = el("table");
  const head = t.createTHead().insertRow();
  columns.forEach((c, i) => {
    const th = el("th", c);
    if (types[i] === "int" || types[i] === "real") th.className = "n";
    head.append(th);
  });
  const body = t.createTBody();
  const fill = (rows) => {
    for (const r of rows) body.insertRow().append(...r.map((v, i) => cell(v, types[i])));
  };
  fill(rows.slice(0, PLAIN));
  const wrap = el("div", undefined, "scroll");
  wrap.tabIndex = 0;
  wrap.append(t);
  if (rows.length > PLAIN) {
    const more = el("button", `Show all ${rows.length.toLocaleString("en")}`, "ghost");
    more.addEventListener("click", () => { fill(rows.slice(PLAIN)); more.remove(); });
    wrap.append(more);
  }
  return wrap;
}

function answer(a) {
  const box = el("div", undefined, "answer");
  if (!a.columns.length) {
    box.append(el("p", a.rows.length ? "Yes." : "No.", "meta"));
    return box;
  }
  box.append(el("p", a.rows.length ? count(a.rows.length, "row") : "Nothing found.", "meta"));
  if (a.rows.length) box.append(table(a));
  return box;
}

function place({ line, column }) {
  return line ? `line ${line}, column ${column}: ` : "";
}

function problem(e) {
  const box = el("div");
  if (!e.violated) {
    box.append(el("p", place(e) + e.message, "err"));
    return box;
  }
  const { constraint, found, more } = e.violated;
  box.append(el("p", "This would break a constraint, so nothing has changed:", "err"), el("pre", constraint));
  const names = Object.keys(found[0] ?? {});
  if (names.length) {
    const types = names.map((n) => (typeof found[0][n] === "number" ? "int" : "text"));
    const rows = found.map((f) => names.map((n) => f[n]));
    box.append(el("p", more ? "For example with" : "With", "meta"), table({ columns: names, types, rows }));
  }
  return box;
}

function show(out) {
  const all = [];
  if (out.error) all.push(problem(out.error));
  else {
    const did = [];
    if (out.changed) did.push(`${count(out.changed, "row")} changed`);
    if (out.tx) did.push(`transaction ${out.tx}`);
    if (!out.answers.length && !did.length) did.push(out.keep ? "Done" : "Nothing to do: it was so already");
    did.push(`${out.ms.toFixed(1)} ms`);
    all.push(el("p", did.join(" · "), "meta"));
    for (const w of out.warnings) all.push(el("p", `Note: ${place(w)}${w.message}`, "note"));
    all.push(...out.answers.map(answer));
  }
  $("out").replaceChildren(...all);
}

// ---------------------------------------------------------------- the page

/**
 * `store`: the key in the browser's storage. `presets`: {title, about, program, values, change}.
 * `data`: the first program, or `url` where it is. `loaded`: what to say of it.
 */
export async function start({ store, presets, data, url, loaded }) {
  const status = $("status"), msg = $("msg"), bar = $("bar").firstElementChild;
  const say = (text, how) => { msg.textContent = text; status.className = how; };
  const engine = new Engine((text, fraction) => {
    msg.textContent = text;
    if (fraction !== undefined) bar.style.width = `${100 * fraction}%`;
  });
  // The programs that changed something, each with its values and time. `at` is when the data was
  // first loaded here.
  let at = Date.now(), kept = [];
  let busy = false;

  function read() {
    try {
      const old = JSON.parse(localStorage.getItem(store));
      if (Array.isArray(old?.kept) && Number.isFinite(old.at)) ({ at, kept } = old);
    } catch {
      // Then there is nothing to go on from.
    }
  }

  function save() {
    try {
      localStorage.setItem(store, JSON.stringify({ at, kept }));
    } catch (e) {
      say(`This browser couldn't keep that, so it will be gone when you come back: ${e.message}`, "error");
    }
  }

  function log() {
    $("log").replaceChildren(...kept.map((k) => {
      const li = el("li");
      const b = el("button", k.program.trim().split("\n").find((l) => !l.startsWith("%")) ?? k.program, "link");
      b.title = "Put it in the editor";
      b.addEventListener("click", () => edit(k));
      li.append(b);
      return li;
    }));
    $("kept").hidden = !kept.length;
  }

  function edit({ program, values = "" }) {
    const q = $("q");
    q.value = program;
    $("values").value = values;
    q.style.height = "auto";
    q.style.height = `${Math.min(Math.max(q.scrollHeight + 4, 180), 560)}px`;
  }

  function choose(i) {
    edit(presets[i]);
    for (const b of $("presets").children) b.setAttribute("aria-pressed", String(Number(b.dataset.i) === i));
    if (!presets[i].change) return run();
    const p = el("p", "This one changes the database. Press Run to do it.", "meta");
    $("out").replaceChildren(p);
  }

  async function holds() {
    const all = await engine.call("source");
    const box = $("holds");
    const relation = (r) => {
      const d = el("details");
      const s = el("summary", r.name);
      s.append(el("span", ` ${r.columns.map((c) => c.name).join(", ")}`));
      d.append(s, el("pre", r.text));
      const ask = el("button", "Show some rows", "link");
      ask.addEventListener("click", () => {
        // A variable leaves out the rows without a value.
        const all = r.columns.filter((c) => !c.type.endsWith("?")).map((c) => `${c.name}: ${variable(c.name)}`);
        edit({ program: `?- ${r.name}(${all.join(", ")}) limit 20.` });
        run();
      });
      d.append(ask);
      return d;
    };
    const rest = all.filter((s) => s.kind !== "relation");
    box.replaceChildren(...all.filter((s) => s.kind === "relation").map(relation));
    if (rest.length) box.append(el("h3", "Rules and constraints"), ...rest.map((s) => el("pre", s.text)));
  }

  async function run() {
    if (busy) return;
    const k = { program: $("q").value, values: $("values").value.trim(), at: Date.now() };
    running(true);
    try {
      const out = await engine.call("run", k);
      show(out);
      if (out.keep) {
        kept.push(k);
        save();
        log();
        await holds();
      }
    } catch (e) {
      $("out").replaceChildren(el("p", e.message, "err"));
      // Errors in a program come as an answer. So the engine was stopped, or broke down.
      engine.stop("");
      await load();
    } finally {
      running(false);
    }
  }

  function running(yes) {
    busy = yes;
    $("run").disabled = yes;
    $("stop").hidden = !yes;
  }

  async function load() {
    running(true);
    $("stop").hidden = true;
    $("reset").disabled = true;
    status.className = "";
    engine.start();
    try {
      const { first, again, failed } = await engine.call("load", { data, url: url?.href, at, kept });
      const lost = kept.length - again.length;
      const mine = again.length ? ` ${count(again.length, "change")} of yours came back, too.` : "";
      const but = lost ? ` ${count(lost, "change")} of yours failed and stayed out: ${failed}` : "";
      say(`Ready: ${count(first.changed, "row")} of ${loaded} in ${(first.ms / 1000).toFixed(1)} s.${mine}${but}`, "ready");
      // What failed stays in the storage until something new is kept.
      kept = kept.slice(0, again.length);
      log();
      await holds();
      return true;
    } catch (e) {
      const build = url && /HTTP 404/.test(e.message) ? " Build the data first, with web/pokedex/build-data.py." : "";
      say(`Could not start: ${e.message}.${build}`, "error");
      return false;
    } finally {
      running(false);
      $("reset").disabled = false;
    }
  }

  presets.forEach(({ title, about }, i) => {
    const b = el("button", undefined, "preset");
    b.type = "button";
    b.dataset.i = i;
    b.append(el("b", title), el("span", about));
    b.addEventListener("click", () => {
      if (busy) return;
      choose(i);
      // With one column, the editor is above the examples.
      if (matchMedia("(max-width: 900px)").matches) $("work").scrollIntoView();
    });
    $("presets").append(b);
  });
  edit(presets[0]);
  read();
  if (!(await load())) return;

  $("run").addEventListener("click", run);
  $("stop").addEventListener("click", () => {
    engine.stop("Stopped. The database is loaded again, with all that you had changed.");
  });
  $("reset").addEventListener("click", async () => {
    if (busy || !confirm("Forget your changes and start again?")) return;
    localStorage.removeItem(store);
    engine.stop("Reset.");
    [at, kept] = [Date.now(), []];
    if (await load()) choose(0);
  });
  for (const id of ["q", "values"]) {
    $(id).addEventListener("keydown", (e) => {
      if (e.key !== "Enter" || !(e.ctrlKey || e.metaKey)) return;
      e.preventDefault();
      run();
    });
  }
  choose(0);
}

/** A variable for a column: `sp_attack` is `Sp_attack`. */
function variable(column) {
  return column[0].toUpperCase() + column.slice(1);
}
