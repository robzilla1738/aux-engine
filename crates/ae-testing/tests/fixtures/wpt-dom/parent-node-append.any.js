// META: global=window
test(function () {
  var host = document.createElement("div");
  host.append("a", document.createElement("em"), "b");
  assert_equals(host.childNodes.length, 3);
  assert_equals(host.textContent, "ab");
  assert_equals(host.children.length, 1);
}, "any.js files are executed as a single script block");
