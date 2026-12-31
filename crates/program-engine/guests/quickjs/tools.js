// Bind exact names without evaluating any of their characters as source.
const tools = (() => {
  const table = Object.create(null);
  for (const name of bindings.names) table[name] = args => request(name, args);
  return Object.freeze(table);
})();
