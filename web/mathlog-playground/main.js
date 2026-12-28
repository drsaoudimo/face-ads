// mathlog playground: instantiate the wasm and run mathlog source in the browser.
const WASM_URL = "mlwasm.wasm";
const OUT_OFF = 0x100000; // 1 MiB — keep output away from the source buffer at 0

let ml_run = null;
let memory = null;
let ready = false;

async function init() {
  const resp = await fetch(WASM_URL);
  const bytes = await resp.arrayBuffer();
  const mod = await WebAssembly.compile(bytes);
  const inst = await WebAssembly.instantiate(mod, {});
  memory = inst.exports.memory;
  ml_run = inst.exports.ml_run;
  ready = true;
  setStatus("wasm ready");
}

function ensureMemory() {
  while (memory.buffer.byteLength < OUT_OFF + 1024 * 1024) {
    memory.grow(256); // 256 pages = 16 MiB per grow
  }
}

function run() {
  if (!ready) { setStatus("wasm not ready"); return; }
  const code = document.getElementById("code").value;
  const src = new TextEncoder().encode(code);
  ensureMemory();
  const mem = new Uint8Array(memory.buffer);
  mem.set(src, 0);
  const cap = memory.buffer.byteLength - OUT_OFF;
  let n = ml_run(0, src.length, OUT_OFF, cap);
  if (n === -1) {
    // output too large for the current buffer: grow and retry once
    memory.grow(512);
    const mem2 = new Uint8Array(memory.buffer);
    n = ml_run(0, src.length, OUT_OFF, memory.buffer.byteLength - OUT_OFF);
    if (n === -1) { document.getElementById("output").textContent = "error: output too large"; return; }
    writeOut(mem2, n);
    return;
  }
  if (n === -2) { document.getElementById("output").textContent = "error: invalid input encoding"; return; }
  const mem2 = new Uint8Array(memory.buffer);
  writeOut(mem2, n);
}

function writeOut(mem, n) {
  const out = new TextDecoder().decode(mem.subarray(OUT_OFF, OUT_OFF + n));
  document.getElementById("output").textContent = out.length ? out : "(no output)";
  setStatus("done");
}

function setStatus(s) { document.getElementById("status").textContent = s; }

document.getElementById("run").addEventListener("click", run);
document.getElementById("code").addEventListener("keydown", (e) => {
  if ((e.ctrlKey || e.metaKey) && e.key === "Enter") { e.preventDefault(); run(); }
});

init().catch((e) => setStatus("wasm load failed: " + e.message));