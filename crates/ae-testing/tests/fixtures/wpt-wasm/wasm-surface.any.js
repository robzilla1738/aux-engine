test(() => {
  const bytes = new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0]);
  const module = new WebAssembly.Module(bytes);
  assert_true(WebAssembly.validate(bytes), "validate");
  const instance = new WebAssembly.Instance(module);
  assert_equals(Object.getPrototypeOf(instance.exports), null, "exports prototype");
  assert_false(Object.isExtensible(instance.exports), "exports extensible");
  assert_throws_js(TypeError, () => WebAssembly.Module(bytes), "Module requires new");
}, "module surface");
