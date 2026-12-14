// `cargo xtask jsc-test`: what the port has to get right on rust_os. Each line it prints is
// checked by xtask; a failed check throws, so the run ends with a non-zero status.
function check(name, got, want) {
    if (String(got) !== String(want)) throw new Error(`${name}: got ${got}, want ${want}`);
    print("ok " + name);
}
check("closures", [1, 2, 3, 4, 5].map(x => x * x).join(","), "1,4,9,16,25");
class Point { #x; constructor(x) { this.#x = x; } get x() { return this.#x; } }
check("classes", new Point(7).x + " " + (({ a: null }).a?.b ?? "none"), "7 none");
check("bigint", 2n ** 64n, "18446744073709551616");
check("regexp", "2026-12-13".replace(/(?<y>\d+)-(?<m>\d+)-(?<d>\d+)/u, "$<d>/$<m>/$<y>"), "13/12/2026");
check("intl", new Intl.NumberFormat("de-DE").format(1234567.891), "1.234.567,891");
check("date", new Date(0).toISOString(), "1970-01-01T00:00:00.000Z");
check("float", Math.sqrt(2).toFixed(10) + " " + (0.1 + 0.2), "1.4142135624 0.30000000000000004");
check("json", JSON.stringify(JSON.parse('{"a":[1,"é",true]}')), '{"a":[1,"é",true]}');
// Allocate enough to make the collector run several times, keeping some objects alive.
const keep = [];
for (let i = 0; i < 2000000; i++) { const o = { i, s: "x" + i }; if (i % 1000 === 0) keep.push(o); }
check("gc", keep.length + " " + keep[1999].s, "2000 x1999000");
function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); }
let t = Date.now();
check("fib", fib(30), 832040);
print("fib(30) took " + (Date.now() - t) + " ms");
// Code hot enough to be compiled by every JIT tier, with its types changing late (deoptimisation).
function add(a, b) { return a + b; }
let total = 0;
t = Date.now();
for (let i = 0; i < 5e7; i++) total = add(total, i & 7);
check("jit", total + " " + add("a", "b"), "175000000 ab");
print("5e7 calls took " + (Date.now() - t) + " ms");
// (module (func (export "add") (param i32 i32) (result i32) local.get 0 local.get 1 i32.add))
const wasm = new Uint8Array([0,97,115,109,1,0,0,0,1,7,1,96,2,127,127,1,127,3,2,1,0,7,7,1,3,97,100,100,0,0,10,9,1,7,0,32,0,32,1,106,11]);
const adder = new WebAssembly.Instance(new WebAssembly.Module(wasm)).exports.add;
let w = 0;
for (let i = 0; i < 1e6; i++) w = adder(w, 1);
check("wasm", w, 1000000);
let caught = "";
try { (function deep() { deep(); })(); } catch (e) { caught = e.constructor.name; }
check("stack overflow", caught, "RangeError");
Promise.resolve(41).then(v => check("promise", v + 1, 42));
(async () => {
    const v = await new Promise(r => setTimeout(() => r("timer"), 10));
    check("async", v, "timer");
    print("jsc-test done");
})();
