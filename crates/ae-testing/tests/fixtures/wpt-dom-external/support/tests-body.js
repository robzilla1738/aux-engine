// The whole test body of external-test-body.html, carried by an include.
test(function () {
  assert_equals(window.srcValue(), "from-external", "the helper ran first");
}, "an external script can carry the test body");
