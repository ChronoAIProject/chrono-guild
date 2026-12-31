// Runs before the host prelude and user source, in the same metered realm.
(() => {
  for (const prototype of [
    Function.prototype,
    Object.getPrototypeOf(async function () {}),
    Object.getPrototypeOf(function* () {}),
    Object.getPrototypeOf(async function* () {}),
  ]) {
    Object.defineProperty(prototype, "constructor", {value: undefined});
  }
  for (const prototype of [
    Object.prototype, Array.prototype, Number.prototype, BigInt.prototype,
    Object.getPrototypeOf(Uint8Array.prototype),
  ]) {
    delete prototype.toLocaleString;
  }
  delete String.prototype.localeCompare;
  delete String.prototype.toLocaleLowerCase;
  delete String.prototype.toLocaleUpperCase;
  for (const name of [
    "Function", "eval", "WeakMap", "WeakSet", "SharedArrayBuffer",
    "DataView", "Float16Array", "Float32Array", "Float64Array",
  ]) {
    delete globalThis[name];
  }
  function freeze(value) {
    if (value !== null && typeof value === "object") {
      for (const key of Object.keys(value)) freeze(value[key]);
      Object.freeze(value);
    }
  }
  freeze(input);
  freeze(bindings);
  Object.freeze(console);
})();
