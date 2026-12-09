// META: global=window, script=support/meta-helper.js
test(function () {
  assert_equals(window.wptMetaRuns, 1, "the META helper ran exactly once");
  assert_equals(window.metaValue, "meta");
}, "a META script include is evaluated before the file body");
