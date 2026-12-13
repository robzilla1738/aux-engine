/* eslint-disable anti-slop/no-runtime-typeof -- this file implements the WPT testharness.js runtime contract over dynamically typed page values; typeof is the API. */
// Minimal, engine-owned WPT `testharness.js` surface for the Aux Engine DOM runner.
//
// This file is not vendored WPT code: it is written against the semantics that the
// DOM tests in `dom/nodes` rely on, and it only exposes the synchronous harness
// surface, promise tests, and queued async tests. The runner evaluates this prelude
// once per test file before the file's own scripts, then reads
// `JSON.stringify(__wpt.results)`.
//
// The whole harness is one IIFE. Browser testharness.js installs its functions as
// configurable properties of the global object, not as top-level declarations, so a
// test file may legally shadow a harness name with `let test = ...`. Declaring the
// functions at script top level here would make that a redeclaration SyntaxError,
// so the state lives in `__wpt` and the functions are assigned onto `window`.
//
// Deliberate limits, all reported honestly instead of faked:
//   * `async_test` runs on a deterministic queue. A zero-delay
//     `step_timeout(fn, 0)` is a microtask, so it runs before the file's scripts
//     finish and the outcome is reproducible. A positive delay goes to the
//     realm's timer queue; the runner pumps that queue on a virtual clock, so
//     the delay is observed in order without sleeping. An async test that has
//     not settled when the queue and the timers are drained and the file
//     finishes is FAIL ("did not settle"), never PASS.
//   * A step that is still queued after its test settled is discarded with a
//     visible harness ERROR row instead of running against a completed test.
//   * A `promise_test` whose promise has not settled when the file's scripts finish
//     is FAIL ("did not settle"), never PASS.
//   * `setup({single_test: true})` files run their top-level assertions against one
//     row. An exception that escapes that script marks the row FAIL; later
//     assertions in the same block do not run because the engine cannot resume a
//     script after an uncaught exception.
//   * The `test_driver` shim installs only the hooks the DOM bridge can perform
//     (`click`); `get_computed_label`, `get_computed_role`, and `send_keys` stay
//     absent and report UNSUPPORTED. See the `test_driver` section below.
//
// Status vocabulary: PENDING, PASS, FAIL, ERROR, UNSUPPORTED. The Rust side
// re-classifies FAIL rows whose `error_name`/message name a missing bridge global
// as UNSUPPORTED, so there is one classification authority per concern.

(function () {
  // Upper bound on zero-delay steps drained for one file. A runaway
  // `step_timeout` chain becomes one harness ERROR row instead of a hang or a
  // fuel-exhaustion host error whose shape depends on the block being run.
  var STEP_LIMIT = 10000;

  var state = {
    results: [],
    file: "",
    single: null,
    singleDone: false,
    cleanups: [],
    // The test whose body is currently running, for the global add_cleanup.
    // Deterministic test queue: `{ entry, object, func }` in registration order.
    // `entry` is null for the global `step_timeout()`, which belongs to no test.
    queue: [],
    pumping: false,
    stepLimit: STEP_LIMIT
  };

  function format_value(value, seen) {
    if (value === undefined) {
      return "undefined";
    }
    if (value === null) {
      return "null";
    }
    var type = typeof value;
    if (type === "string") {
      return JSON.stringify(value);
    }
    if (type === "number" || type === "boolean" || type === "bigint" || type === "symbol") {
      return String(value);
    }
    if (type === "function") {
      return "function " + (value.name || "<anonymous>");
    }
    if (!seen) {
      seen = [];
    }
    if (seen.indexOf(value) !== -1) {
      return "<cycle>";
    }
    var next = seen.slice(0);
    next.push(value);
    // A Web IDL prototype can expose an own or inherited `length` accessor that
    // rejects a foreign receiver. Reading it to decide whether the value is
    // array-like must not throw out of a diagnostic.
    var array_length;
    try {
      array_length = value.length;
    } catch {
      array_length = undefined;
    }
    try {
      if (typeof value.nodeType === "number" && typeof value.nodeName === "string") {
        var label = String(value.nodeName);
        if (value.nodeType === 1 && typeof value.id === "string" && value.id !== "") {
          label += "#" + value.id;
        }
        return label + " node";
      }
      if (typeof array_length === "number") {
        var items = [];
        var limit = array_length < 20 ? array_length : 20;
        var index = 0;
        while (index < limit) {
          items.push(format_value(value[index], next));
          index += 1;
        }
        if (array_length > limit) {
          items.push("...");
        }
        return "[" + items.join(", ") + "]";
      }
    } catch (error) {
      return "<unreadable " + error_name(error) + ">";
    }
    var keys = Object.keys(value);
    var parts = [];
    var key_index = 0;
    while (key_index < keys.length && key_index < 10) {
      var key = keys[key_index];
      // Never invoke an accessor while formatting. A Web IDL attribute getter
      // rejects a foreign receiver, and a diagnostic must not run test code or
      // turn a comparison into an uncaught exception.
      var descriptor = Object.getOwnPropertyDescriptor(value, key);
      if (descriptor && typeof descriptor.get === "function") {
        parts.push(key + ": <getter>");
      } else {
        try {
          parts.push(key + ": " + format_value(value[key], next));
        } catch (error) {
          parts.push(key + ": <throws " + error_name(error) + ">");
        }
      }
      key_index += 1;
    }
    return "{" + parts.join(", ") + "}";
  }

  function substitute(template, params) {
    if (!params) {
      return template;
    }
    return template.replace(/\$\{([A-Za-z_][A-Za-z0-9_]*)\}/g, function (match, key) {
      if (Object.prototype.hasOwnProperty.call(params, key)) {
        return format_value(params[key]);
      }
      return match;
    });
  }

  function assertion(message) {
    var error = new Error(message);
    error.name = "AssertionError";
    return error;
  }

  function assert(condition, assertion_name, description, detail, params) {
    if (condition) {
      return;
    }
    var message = assertion_name;
    if (description) {
      message += ": " + description;
    }
    if (detail) {
      message += ": " + substitute(detail, params);
    }
    throw assertion(message);
  }

  function error_name(error) {
    if (error && typeof error === "object" && typeof error.name === "string") {
      return error.name;
    }
    return "";
  }

  function error_message(error) {
    if (error === null || error === undefined) {
      return String(error);
    }
    if (typeof error === "object" || typeof error === "function") {
      var name = error_name(error);
      var message = typeof error.message === "string" ? error.message : String(error);
      if (name === "" || name === "AssertionError") {
        return message;
      }
      return message === "" ? name : name + ": " + message;
    }
    return String(error);
  }

  function status_of_error(error) {
    if (error && typeof error === "object" && typeof error.__wpt_status === "string") {
      return error.__wpt_status;
    }
    return "FAIL";
  }

  var current_entry = null;

  function begin(name, kind) {
    var entry = {
      name: String(name),
      status: "PENDING",
      message: "",
      error_name: "",
      kind: kind
    };
    state.results.push(entry);
    return entry;
  }

  function settle(entry, status, message, name) {
    if (entry.status !== "PENDING") {
      return;
    }
    entry.status = status;
    entry.message = message;
    entry.error_name = name || "";
    // Spec: testharness.js runs a test's cleanups as soon as that test
    // settles, before the next test starts. Deferring them to end of file
    // leaks elements between tests and changes observable document state.
    run_cleanups(entry);
  }

  function run_cleanups(entry) {
    var remaining = [];
    var index = 0;
    while (index < state.cleanups.length) {
      var record = state.cleanups[index];
      if (record.entry === entry) {
        try {
          record.func();
        } catch (error) {
          var cleanup = begin("cleanup()", "harness");
          settle(cleanup, "ERROR", error_message(error), error_name(error));
        }
      } else {
        remaining.push(record);
      }
      index += 1;
    }
    state.cleanups = remaining;
  }

  function fail(entry, error) {
    settle(entry, status_of_error(error), error_message(error), error_name(error));
  }

  // A row that belongs to the harness rather than to a test the file declared.
  function note(name, status, message, error) {
    var row = begin(name, "harness");
    settle(row, status, message, error || "");
    return row;
  }

  function enqueue(entry, object, func) {
    state.queue.push({ entry: entry, object: object, func: func });
    schedule_pump();
  }

  // Zero-delay steps are microtasks: the realm checkpoints promise jobs after
  // every script eval, so the queue also drains before the file's next script
  // block and before `finish()`. The runner calls `__wpt.pump()` explicitly as
  // well, and pumping is re-entrant-safe, so the observed order never depends on
  // which mechanism reaches the queue first.
  function schedule_pump() {
    Promise.resolve().then(function () {
      state.pump();
    });
  }

  function step_delay(timeout) {
    if (timeout === undefined || timeout === null) {
      return 0;
    }
    return Number(timeout);
  }

  // Spec: `testharness.js` `Test.prototype.step_timeout`. A zero (or negative)
  // delay is a microtask, which orders deterministically against the file's
  // other steps. A positive delay goes through the realm's timer queue; the
  // runner pumps a virtual clock, so the step runs at its declared delay in
  // order with the other pending timers instead of sleeping.
  function schedule_step(entry, object, func, timeout) {
    var delay = step_delay(timeout);
    if (!(delay > 0)) {
      enqueue(entry, object, func);
      return 0;
    }
    if (typeof window.setTimeout !== "function") {
      settle(
        entry,
        "UNSUPPORTED",
        "step_timeout(" + format_value(delay) + ") needs a timer and this realm has none",
        ""
      );
      return 0;
    }
    return window.setTimeout(function () {
      run_step({ entry: entry, object: object, func: func });
    }, delay);
  }

  function run_step(task) {
    if (task.entry !== null && task.entry.status !== "PENDING") {
      note(
        "step_timeout(" + task.entry.name + ")",
        "ERROR",
        "a queued step ran after its test settled and was discarded",
        ""
      );
      return;
    }
    if (typeof task.func !== "function") {
      if (task.entry !== null) {
        fail(task.entry, assertion("step_timeout() requires a function"));
      } else {
        note("step_timeout()", "ERROR", "step_timeout() requires a function", "TypeError");
      }
      return;
    }
    try {
      task.func.call(task.object === null ? window : task.object);
    } catch (error) {
      if (task.entry !== null) {
        fail(task.entry, error);
      } else {
        note("step_timeout()", status_of_error(error), error_message(error), error_name(error));
      }
    }
  }

  function test_name(func, name) {
    if (typeof name === "string" && name !== "") {
      return name;
    }
    if (typeof func === "string" && func !== "") {
      return func;
    }
    if (typeof name === "string") {
      return name;
    }
    if (typeof func === "function" && typeof func.name === "string" && func.name !== "") {
      return func.name;
    }
    return "<unnamed test>";
  }

  function make_test_object(entry) {
    var object = {
      name: entry.name,
      step: function (func) {
        if (typeof func !== "function") {
          return;
        }
        try {
          func.call(this);
        } catch (error) {
          fail(entry, error);
        }
      },
      step_func: function (func) {
        return function () {
          try {
            return func.apply(this, arguments);
          } catch (error) {
            fail(entry, error);
            return undefined;
          }
        };
      },
      step_func_done: function (func) {
        return function () {
          try {
            if (typeof func === "function") {
              func.apply(this, arguments);
            }
          } catch (error) {
            fail(entry, error);
            return;
          }
          settle(entry, "PASS", "", "");
        };
      },
      step_timeout: function (func, timeout) {
        return schedule_step(entry, object, func, timeout);
      },
      unreached_func: function (message) {
        return function () {
          fail(entry, assertion("reached unreachable code: " + (message || "")));
        };
      },
      done: function () {
        settle(entry, "PASS", "", "");
      },
      add_cleanup: function (func) {
        if (typeof func === "function") {
          state.cleanups.push({ entry: entry, func: func });
        }
      },
      force_timeout: function () {
        settle(entry, "FAIL", "force_timeout() was called", "TimeoutError");
      }
    };
    return object;
  }

  function call(func, entry) {
    var object = make_test_object(entry);
    var previous = current_entry;
    current_entry = entry;
    try {
      return func.call(object, object);
    } finally {
      current_entry = previous;
    }
  }

  function add_cleanup(func) {
    if (typeof func === "function" && current_entry) {
      state.cleanups.push({ entry: current_entry, func: func });
    }
  }

  function test(func, name, _properties) {
    if (typeof func === "string" && name === undefined) {
      name = func;
      func = null;
    }
    var entry = begin(test_name(func, name), "test");
    if (typeof func !== "function") {
      settle(entry, "ERROR", "test() requires a function", "TypeError");
      return;
    }
    var value;
    try {
      value = call(func, entry);
    } catch (error) {
      fail(entry, error);
      return;
    }
    if (value !== undefined) {
      settle(
        entry,
        "ERROR",
        "test body returned a value; use promise_test for thenables",
        "TypeError"
      );
      return;
    }
    settle(entry, "PASS", "", "");
  }

  function promise_test(func, name, _properties) {
    if (typeof func === "string" && name === undefined) {
      name = func;
      func = null;
    }
    var entry = begin(test_name(func, name), "promise");
    if (typeof func !== "function") {
      settle(entry, "ERROR", "promise_test() requires a function", "TypeError");
      return;
    }
    var promise;
    try {
      promise = call(func, entry);
    } catch (error) {
      fail(entry, error);
      return;
    }
    if (!promise || typeof promise.then !== "function") {
      settle(entry, "ERROR", "promise_test body must return a thenable", "TypeError");
      return;
    }
    Promise.resolve(promise).then(
      function () {
        settle(entry, "PASS", "", "");
      },
      function (error) {
        fail(entry, error);
      }
    );
  }

  // Spec: `testharness.js` `async_test`. The body runs immediately with the test
  // object; the row stays PENDING until `done()`, a `step_func_done` step, or a
  // final failing step settles it. Zero-delay steps are queued, not run inline, so
  // a body that schedules work before it finishes sees the browser's ordering.
  function async_test(func, name, _properties) {
    if (typeof func === "string" && name === undefined) {
      name = func;
      func = null;
    }
    var entry = begin(test_name(func, name), "async");
    var object = make_test_object(entry);
    if (func === null) {
      // testharness.js form: async_test(name).step(function () { ... }).
      // The body is supplied through the test object; nothing runs yet.
      return object;
    }
    if (typeof func !== "function") {
      settle(entry, "ERROR", "async_test() requires a function", "TypeError");
      return object;
    }
    var value;
    try {
      value = func.call(object, object);
    } catch (error) {
      fail(entry, error);
      return object;
    }
    if (value !== undefined) {
      settle(
        entry,
        "ERROR",
        "async_test body returned a value; use promise_test for thenables",
        "TypeError"
      );
    }
    return object;
  }

  // Spec: `testharness.js` global `step_timeout`. It belongs to no test, so a step
  // failure and a missing-timer refusal are harness rows. A failure keeps its own
  // status (FAIL, or UNSUPPORTED for a missing-surface/optional-feature error) so
  // the runner's missing-global upgrade still applies to it.
  function step_timeout(func, timeout) {
    var delay = step_delay(timeout);
    if (!(delay > 0)) {
      enqueue(null, null, func);
      return 0;
    }
    if (typeof window.setTimeout !== "function") {
      note(
        "step_timeout(" + format_value(delay) + ")",
        "UNSUPPORTED",
        "step_timeout(" + format_value(delay) + ") needs a timer and this realm has none",
        ""
      );
      return 0;
    }
    return window.setTimeout(function () {
      run_step({ entry: null, object: null, func: func });
    }, delay);
  }

  function setup(func_or_properties, maybe_properties) {
    var func = null;
    var properties = null;
    if (arguments.length === 2) {
      func = func_or_properties;
      properties = maybe_properties;
    } else if (typeof func_or_properties === "function") {
      func = func_or_properties;
    } else {
      properties = func_or_properties;
    }
    if (properties && properties.single_test) {
      state.single = begin(state.file + " (single test)", "single");
      state.singleDone = false;
    }
    if (func) {
      try {
        func();
      } catch (error) {
        var entry = begin("setup()", "harness");
        settle(entry, "ERROR", error_message(error), error_name(error));
      }
    }
  }

  function promise_setup(func, maybe_properties) {
    if (maybe_properties !== undefined) {
      setup(null, maybe_properties);
    }
    if (typeof func !== "function") {
      var bad = begin("promise_setup()", "harness");
      settle(bad, "ERROR", "promise_setup requires a function", "TypeError");
      return;
    }
    try {
      var p = func();
      Promise.resolve(p).then(undefined, function (error) {
        var entry = begin("promise_setup()", "harness");
        settle(entry, "ERROR", error_message(error), error_name(error));
      });
    } catch (error) {
      var entry2 = begin("promise_setup()", "harness");
      settle(entry2, "ERROR", error_message(error), error_name(error));
    }
  }

  function done() {
    if (state.single !== null) {
      state.singleDone = true;
      settle(state.single, "PASS", "", "");
    }
  }

  function same_value(actual, expected) {
    if (expected !== expected) {
      return actual !== actual;
    }
    if (actual === 0 && expected === 0) {
      return 1 / actual === 1 / expected;
    }
    return actual === expected;
  }

  function assert_true(actual, description) {
    assert(actual === true, "assert_true", description, "expected true got ${actual}", {
      actual: actual
    });
  }

  function assert_false(actual, description) {
    assert(actual === false, "assert_false", description, "expected false got ${actual}", {
      actual: actual
    });
  }

  function assert_equals(actual, expected, description) {
    if (typeof actual !== typeof expected) {
      assert(
        false,
        "assert_equals",
        description,
        "expected (${expected_type}) ${expected} but got (${actual_type}) ${actual}",
        {
          expected: expected,
          expected_type: typeof expected,
          actual: actual,
          actual_type: typeof actual
        }
      );
      return;
    }
    assert(same_value(actual, expected), "assert_equals", description, "expected ${expected} but got ${actual}", {
      expected: expected,
      actual: actual
    });
  }

  function assert_not_equals(actual, expected, description) {
    assert(!same_value(actual, expected), "assert_not_equals", description, "got disallowed value ${actual}", {
      actual: actual
    });
  }

  function assert_array_equals(actual, expected, description) {
    assert(
      typeof actual === "object" && actual !== null && "length" in actual,
      "assert_array_equals",
      description,
      "value is ${actual}, expected array",
      { actual: actual }
    );
    assert(
      actual.length === expected.length,
      "assert_array_equals",
      description,
      "lengths differ: expected ${expected_length}, got ${actual_length}",
      { expected_length: expected.length, actual_length: actual.length }
    );
    var index = 0;
    while (index < actual.length) {
      assert(
        Object.prototype.hasOwnProperty.call(actual, index) ===
          Object.prototype.hasOwnProperty.call(expected, index),
        "assert_array_equals",
        description,
        "property ${index} presence differs",
        { index: index }
      );
      assert(
        same_value(actual[index], expected[index]),
        "assert_array_equals",
        description,
        "expected property ${index} to be ${expected_value} but got ${actual_value}",
        { index: index, expected_value: expected[index], actual_value: actual[index] }
      );
      index += 1;
    }
  }

  function assert_in_array(actual, expected, description) {
    assert(expected.indexOf(actual) !== -1, "assert_in_array", description, "value ${actual} not in array ${expected}", {
      actual: actual,
      expected: expected
    });
  }

  function assert_approx_equals(actual, expected, epsilon, description) {
    assert(
      typeof actual === "number",
      "assert_approx_equals",
      description,
      "expected a number but got a ${type_actual}",
      { type_actual: typeof actual }
    );
    if (isFinite(actual) || isFinite(expected)) {
      assert(
        Math.abs(actual - expected) <= epsilon,
        "assert_approx_equals",
        description,
        "expected ${expected} +/- ${epsilon} but got ${actual}",
        { expected: expected, epsilon: epsilon, actual: actual }
      );
    } else {
      assert_equals(actual, expected, description);
    }
  }

  function assert_array_approx_equals(actual, expected, epsilon, description) {
    assert(
      typeof actual === "object" && actual !== null && "length" in actual,
      "assert_array_approx_equals",
      description,
      "value is ${actual}, expected array",
      { actual: actual }
    );
    assert(
      actual.length === expected.length,
      "assert_array_approx_equals",
      description,
      "lengths differ: expected ${expected_length}, got ${actual_length}",
      { expected_length: expected.length, actual_length: actual.length }
    );
    var index = 0;
    while (index < actual.length) {
      assert(
        Object.prototype.hasOwnProperty.call(actual, index) ===
          Object.prototype.hasOwnProperty.call(expected, index),
        "assert_array_approx_equals",
        description,
        "property ${index} presence differs",
        { index: index }
      );
      assert_approx_equals(actual[index], expected[index], epsilon, description);
      index += 1;
    }
  }

  function assert_greater_than(actual, expected, description) {
    assert(
      typeof actual === "number",
      "assert_greater_than",
      description,
      "expected a number but got a ${type_actual}",
      { type_actual: typeof actual }
    );
    assert(
      actual > expected,
      "assert_greater_than",
      description,
      "expected a number greater than ${expected} but got ${actual}",
      { expected: expected, actual: actual }
    );
  }

  function assert_less_than(actual, expected, description) {
    assert(
      typeof actual === "number",
      "assert_less_than",
      description,
      "expected a number but got a ${type_actual}",
      { type_actual: typeof actual }
    );
    assert(
      actual < expected,
      "assert_less_than",
      description,
      "expected a number less than ${expected} but got ${actual}",
      { expected: expected, actual: actual }
    );
  }

  function assert_greater_than_equal(actual, expected, description) {
    assert(
      typeof actual === "number",
      "assert_greater_than_equal",
      description,
      "expected a number but got a ${type_actual}",
      { type_actual: typeof actual }
    );
    assert(
      actual >= expected,
      "assert_greater_than_equal",
      description,
      "expected a number greater than or equal to ${expected} but got ${actual}",
      { expected: expected, actual: actual }
    );
  }

  function assert_less_than_equal(actual, expected, description) {
    assert(
      typeof actual === "number",
      "assert_less_than_equal",
      description,
      "expected a number but got a ${type_actual}",
      { type_actual: typeof actual }
    );
    assert(
      actual <= expected,
      "assert_less_than_equal",
      description,
      "expected a number less than or equal to ${expected} but got ${actual}",
      { expected: expected, actual: actual }
    );
  }

  function assert_between_inclusive(actual, lower, upper, description) {
    assert(
      typeof actual === "number",
      "assert_between_inclusive",
      description,
      "expected a number but got a ${type_actual}",
      { type_actual: typeof actual }
    );
    assert(
      actual >= lower && actual <= upper,
      "assert_between_inclusive",
      description,
      "expected a number between ${lower} and ${upper} (inclusive) but got ${actual}",
      { lower: lower, upper: upper, actual: actual }
    );
  }

  function assert_between_exclusive(actual, lower, upper, description) {
    assert(
      typeof actual === "number",
      "assert_between_exclusive",
      description,
      "expected a number but got a ${type_actual}",
      { type_actual: typeof actual }
    );
    assert(
      actual > lower && actual < upper,
      "assert_between_exclusive",
      description,
      "expected a number between ${lower} and ${upper} (exclusive) but got ${actual}",
      { lower: lower, upper: upper, actual: actual }
    );
  }

  function assert_regexp_match(actual, expected, description) {
    assert(
      expected.test(actual),
      "assert_regexp_match",
      description,
      "expected ${expected} but got ${actual}",
      { expected: expected, actual: actual }
    );
  }

  function assert_own_property(object, property_name, description) {
    assert(
      Object.prototype.hasOwnProperty.call(object, property_name),
      "assert_own_property",
      description,
      "expected property ${property} missing",
      { property: property_name }
    );
  }

  function assert_not_own_property(object, property_name, description) {
    assert(
      !Object.prototype.hasOwnProperty.call(object, property_name),
      "assert_not_own_property",
      description,
      "unexpected property ${property} present",
      { property: property_name }
    );
  }

  function assert_class_string(object, class_string, description) {
    assert_equals(
      Object.prototype.toString.call(object),
      "[object " + class_string + "]",
      description
    );
  }

  function assert_exists(object, property_name, description) {
    assert(
      Object.prototype.hasOwnProperty.call(object, property_name),
      "assert_exists",
      description,
      "expected property ${property} missing",
      { property: property_name }
    );
  }

  function assert_inherits_impl(assertion_name, object, property_name, description) {
    assert(
      (typeof object === "object" && object !== null) || typeof object === "function",
      assertion_name,
      description,
      "provided value is not an object"
    );
    assert(
      "hasOwnProperty" in object,
      assertion_name,
      description,
      "provided value is an object but has no hasOwnProperty method"
    );
    assert(
      !Object.prototype.hasOwnProperty.call(object, property_name),
      assertion_name,
      description,
      "property ${property} found on object expected in prototype chain",
      { property: property_name }
    );
    assert(
      property_name in object,
      assertion_name,
      description,
      "property ${property} not found in prototype chain",
      { property: property_name }
    );
  }

  function assert_inherits(object, property_name, description) {
    assert_inherits_impl("assert_inherits", object, property_name, description);
  }

  function assert_idl_attribute(object, property_name, description) {
    assert_inherits_impl("assert_idl_attribute", object, property_name, description);
  }

  function assert_readonly(object, property_name, description) {
    assert(property_name in object, "assert_readonly", description, "property ${property} not found", {
      property: property_name
    });
    var target = object;
    var descriptor = undefined;
    while (target && descriptor === undefined) {
      descriptor = Object.getOwnPropertyDescriptor(target, property_name);
      target = Object.getPrototypeOf(target);
    }
    assert(
      descriptor !== undefined,
      "assert_readonly",
      description,
      "could not find a descriptor for property ${property}",
      { property: property_name }
    );
    if (Object.prototype.hasOwnProperty.call(descriptor, "value")) {
      assert(
        descriptor.writable === false,
        "assert_readonly",
        description,
        "descriptor [[Writable]] expected false got ${actual}",
        { actual: descriptor.writable }
      );
      return;
    }
    assert(
      descriptor.set === undefined,
      "assert_readonly",
      description,
      "property ${property} is an accessor with a setter",
      { property: property_name }
    );
  }

  function assert_throws_js(constructor, func, description) {
    assert(typeof func === "function", "assert_throws_js", description, "${func} is not a function", {
      func: func
    });
    var threw = false;
    try {
      func.call();
    } catch (error) {
      threw = true;
      assert(
        typeof error === "object" && error !== null,
        "assert_throws_js",
        description,
        "threw a non-object: ${error}",
        { error: error }
      );
      assert(
        typeof constructor === "function",
        "assert_throws_js",
        description,
        "expected constructor is not a constructor"
      );
      assert(
        error instanceof constructor || error.constructor === constructor,
        "assert_throws_js",
        description,
        "threw ${actual} (${actual_name}) expected instance of ${expected}",
        { actual: error, actual_name: error.name, expected: constructor.name }
      );
    }
    assert(threw, "assert_throws_js", description, "${func} did not throw", { func: func });
  }

  // `testharness.js` `assert_throws_exactly`: the thrown value must be the
  // expected value by `same_value`, not merely an instance of a constructor.
  // A primitive expectation is valid, so the comparison is by value identity.
  function assert_throws_exactly(exception, func, description) {
    assert(
      typeof func === "function",
      "assert_throws_exactly",
      description,
      "${func} is not a function",
      { func: func }
    );
    var threw = false;
    try {
      func.call();
    } catch (error) {
      threw = true;
      // An assertion raised by `func` is a harness failure, not the value under
      // test; rethrow it rather than folding it into the expected-value check.
      if (
        typeof error === "object" &&
        error !== null &&
        error.name === "AssertionError"
      ) {
        throw error;
      }
      assert(
        same_value(error, exception),
        "assert_throws_exactly",
        description,
        "expected ${expected} but got ${actual}",
        { expected: exception, actual: error }
      );
    }
    assert(
      threw,
      "assert_throws_exactly",
      description,
      "${func} did not throw",
      { func: func }
    );
  }

  // Spec: `testharness.js` `promise_rejects_js(test, expected, promise,
  // description)`. The rejection is asserted through the same constructor check
  // as `assert_throws_js`, and a fulfilled promise is an unreached() failure so
  // it can never pass silently.
  function promise_rejects_js(test_object, expected, promise, description) {
    return promise.then(
      test_object.unreached_func("Should have rejected: " + (description || "")),
      function (error) {
        assert_throws_js(
          expected,
          function () {
            throw error;
          },
          description
        );
      }
    );
  }

  var promise_rejects_exactly = function (test_object, expected, promise, description) {
    return promise.then(
      test_object.unreached_func("Should have rejected: " + (description || "")),
      function (error) {
        assert(
          error === expected,
          "promise_rejects_exactly",
          description,
          "expected ${expected} but got ${actual}",
          { expected: expected, actual: error }
        );
      }
    );
  };

  var dom_exception_names = {
    1: "IndexSizeError",
    3: "HierarchyRequestError",
    4: "WrongDocumentError",
    5: "InvalidCharacterError",
    7: "NoModificationAllowedError",
    8: "NotFoundError",
    9: "NotSupportedError",
    11: "InvalidStateError",
    12: "SyntaxError",
    13: "InvalidModificationError",
    14: "NamespaceError",
    15: "InvalidAccessError",
    16: "InvalidAccessError",
    17: "TypeMismatchError",
    18: "SecurityError",
    19: "NetworkError",
    20: "AbortError",
    21: "URLMismatchError",
    22: "QuotaExceededError",
    23: "TimeoutError",
    24: "InvalidNodeTypeError",
    25: "DataCloneError"
  };

  // Legacy `DOMException` constant names. `testharness.js` resolves the
  // expected value through `DOMException[type]`, which turns `"INDEX_SIZE_ERR"`
  // into code 1 and then the modern name; the engine does not expose the
  // `DOMException` interface object with its legacy constants yet, so the table
  // is local here. It is an alias map, not a relaxation: the thrown exception
  // must still carry the modern name.
  var dom_exception_legacy_codes = {
    INDEX_SIZE_ERR: 1,
    DOMSTRING_SIZE_ERR: 2,
    HIERARCHY_REQUEST_ERR: 3,
    WRONG_DOCUMENT_ERR: 4,
    INVALID_CHARACTER_ERR: 5,
    NO_DATA_ALLOWED_ERR: 6,
    NO_MODIFICATION_ALLOWED_ERR: 7,
    NOT_FOUND_ERR: 8,
    NOT_SUPPORTED_ERR: 9,
    INUSE_ATTRIBUTE_ERR: 10,
    INVALID_STATE_ERR: 11,
    SYNTAX_ERR: 12,
    INVALID_MODIFICATION_ERR: 13,
    NAMESPACE_ERR: 14,
    INVALID_ACCESS_ERR: 15,
    VALIDATION_ERR: 16,
    TYPE_MISMATCH_ERR: 17,
    SECURITY_ERR: 18,
    NETWORK_ERR: 19,
    ABORT_ERR: 20,
    URL_MISMATCH_ERR: 21,
    QUOTA_EXCEEDED_ERR: 22,
    TIMEOUT_ERR: 23,
    INVALID_NODE_TYPE_ERR: 24,
    DATA_CLONE_ERR: 25
  };

  function dom_exception_name(type) {
    if (typeof type === "number") {
      var name = dom_exception_names[type];
      assert(name !== undefined, "assert_throws_dom", "", "unknown DOMException code ${code}", {
        code: type
      });
      return name;
    }
    if (typeof type === "string") {
      var legacy = dom_exception_legacy_codes[type];
      if (legacy !== undefined) {
        return dom_exception_names[legacy];
      }
    }
    return String(type);
  }

  function assert_throws_dom(type, func_or_constructor, description_or_func, maybe_description) {
    var func;
    var description;
    if (
      func_or_constructor &&
      typeof func_or_constructor === "function" &&
      func_or_constructor.name === "DOMException"
    ) {
      func = description_or_func;
      description = maybe_description;
    } else {
      func = func_or_constructor;
      description = description_or_func;
    }
    var expected_name = dom_exception_name(type);
    var threw = false;
    try {
      func.call();
    } catch (error) {
      threw = true;
      assert(
        typeof error === "object" && error !== null,
        "assert_throws_dom",
        description,
        "threw a non-object: ${error} with type ${type}",
        { error: error, type: typeof error }
      );
      assert(
        error.name === expected_name,
        "assert_throws_dom",
        description,
        "expected ${expected} but got ${actual}",
        { expected: expected_name, actual: error.name }
      );
    }
    assert(threw, "assert_throws_dom", description, "${func} did not throw", { func: func });
  }

  function assert_unreached(description) {
    assert(false, "assert_unreached", description, "reached unreachable code");
  }

  function assert_implements(condition, description) {
    assert(!!condition, "assert_implements", description);
  }

  function assert_implements_optional(condition, description) {
    if (condition) {
      return;
    }
    var error = new Error(
      "assert_implements_optional: " + (description || "optional feature is not implemented")
    );
    error.name = "OptionalFeatureUnsupportedError";
    error.__wpt_status = "UNSUPPORTED";
    throw error;
  }

  // --- test_driver -----------------------------------------------------------
  //
  // WPT's `resources/testdriver.js` is a thin delegate: each method forwards to
  // the browser-owned `window.test_driver_internal` hook and returns its result.
  // This section reproduces that contract so a test written against `test_driver`
  // runs unmodified, and installs only the hooks the DOM bridge can actually
  // perform. A hook that is not installed stays absent, so calling it reports
  // UNSUPPORTED naming `test_driver_internal.<method>` instead of pretending the
  // action happened.
  //
  // Installed hook:
  //   * `click(element)` — one `click` event dispatched at the element (UI Events
  //     `click`; WHATWG DOM §2.9 dispatch). The bridge has no pointer input, no
  //     hit testing, and no activation behavior, so this is an element-targeted
  //     event, not a user click: listeners, bubbling, and `preventDefault()` are
  //     real, `isTrusted` is false, and no default action runs.
  //
  // Absent hooks, each because the bridge has no such surface:
  //   * `get_computed_label`/`get_computed_role` — accessibility tree (AccName
  //     1.2, HTML-AAM); the bridge exposes no accessibility projection.
  //   * `send_keys` — focused key input: `KeyboardEvent`, focus, caret, and
  //     selection editing.
  //
  // The delegate resolves the hook on every call, so an embedder (or a binding
  // that grows a real driver bridge) can install or replace
  // `window.test_driver_internal` and the shim picks it up without a second copy
  // of the surface.

  function unsupported_hook(method) {
    var error = new TypeError("test_driver_internal." + method + " is not a function");
    error.__wpt_status = "UNSUPPORTED";
    return error;
  }

  function require_element(element, method) {
    // Duck-typed brand check: an element wrapper is an object with nodeType 1
    // that inherits `Node.dispatchEvent` (WHATWG DOM §4.4–§4.5).
    if (
      element === null ||
      element === undefined ||
      element.nodeType !== 1 ||
      element.dispatchEvent === undefined
    ) {
      throw new TypeError("test_driver." + method + " requires an Element");
    }
  }

  var test_driver_internal = {
    click: function (element) {
      require_element(element, "click");
      var target = element;
      if (
        typeof element.getBoundingClientRect === "function" &&
        typeof document.elementFromPoint === "function" &&
        (!element.getRootNode || element.getRootNode() === document)
      ) {
        var r = element.getBoundingClientRect();
        if (r && r.width > 0 && r.height > 0) {
          var hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
          if (hit !== null && hit !== undefined) {
            target = hit;
          }
        }
      }
      if (target.click !== undefined && target.click !== null) {
        target.click();
        return undefined;
      }
      target.dispatchEvent(new Event("click", { bubbles: true, cancelable: true, composed: true }));
      return undefined;
    },
    action_sequence: function (actions) {
      if (!Array.isArray(actions)) {
        throw unsupported_hook("action_sequence");
      }
      for (var i = 0; i < actions.length; i++) {
        var seq = actions[i];
        if (!seq || (seq.type !== "pointer" && seq.type !== "none")) {
          throw unsupported_hook("action_sequence");
        }
        var steps = seq.actions || [];
        for (var j = 0; j < steps.length; j++) {
          var step = steps[j];
          if (!step) {
            continue;
          }
          if (step.type === "pointerMove" && typeof window.__aeSetPointer === "function") {
            var px = Number(step.x) || 0;
            var py = Number(step.y) || 0;
            var origin = step.origin;
            if (origin && typeof origin === "object" && origin.nodeType === 1 && typeof origin.getBoundingClientRect === "function") {
              var rect = origin.getBoundingClientRect();
              px += rect.left + rect.width / 2;
              py += rect.top + rect.height / 2;
            }
            window.__aeSetPointer(px, py);
          } else if (step.type !== "pause" && step.type !== "pointerMove") {
            throw unsupported_hook("action_sequence");
          }
        }
      }
      return undefined;
    }
  };

  function test_driver_call(method, args) {
    var internal = window.test_driver_internal;
    var hook = internal === undefined || internal === null ? undefined : internal[method];
    if (typeof hook !== "function") {
      throw unsupported_hook(method);
    }
    // The driver contract is asynchronous, so a synchronous hook is wrapped and
    // both `await test_driver.click(el)` and `return test_driver.click(el)` work.
    return Promise.resolve(hook.apply(internal, args));
  }

  var test_driver = {
    click: function (element) {
      return test_driver_call("click", [element]);
    },
    send_keys: function (element, keys) {
      return test_driver_call("send_keys", [element, keys]);
    },
    get_computed_label: function (element) {
      return test_driver_call("get_computed_label", [element]);
    },
    get_computed_role: function (element) {
      return test_driver_call("get_computed_role", [element]);
    },
    action_sequence: function (actions, context) {
      return test_driver_call("action_sequence", [actions, context]);
    }
  };

  state.singleError = function (name, message) {
    if (state.single === null) {
      return false;
    }
    state.singleDone = true;
    settle(state.single, "FAIL", message, name);
    return true;
  };

  // True while any declared row is still PENDING. The runner pumps the realm's
  // timer queue only while a test can still observe a callback: once every row
  // has settled the file is finished, so leftover timers are abandoned the way
  // a closing test page abandons them instead of being run against a settled
  // harness.
  state.hasPending = function () {
    var index = 0;
    while (index < state.results.length) {
      if (state.results[index].status === "PENDING") {
        return true;
      }
      index += 1;
    }
    return false;
  };

  state.pump = function () {
    if (state.pumping) {
      return 0;
    }
    state.pumping = true;
    var executed = 0;
    try {
      while (state.queue.length > 0) {
        if (executed >= state.stepLimit) {
          state.queue = [];
          note(
            "async step queue",
            "ERROR",
            "the zero-delay step queue exceeded " +
              state.stepLimit +
              " steps and the remaining steps were dropped",
            "TimeoutError"
          );
          break;
        }
        var task = state.queue.shift();
        executed += 1;
        run_step(task);
      }
    } finally {
      state.pumping = false;
    }
    return executed;
  };

  state.finish = function () {
    // Drain what the file left behind before judging the rows: a zero-delay step
    // queued by the last script block is still part of that file.
    state.pump();
    var index = 0;
    while (index < state.results.length) {
      var entry = state.results[index];
      if (entry.status === "PENDING") {
        entry.status = "FAIL";
        entry.message =
          entry.kind === "async"
            ? "async test did not settle before the runner finished; a pending step needs a host event"
            : "test did not settle before the runner finished";
        entry.error_name = "AssertionError";
      }
      index += 1;
    }
    index = 0;
    while (index < state.cleanups.length) {
      try {
        state.cleanups[index].func();
      } catch (error) {
        var cleanup = begin("cleanup()", "harness");
        settle(cleanup, "ERROR", error_message(error), error_name(error));
      }
      index += 1;
    }
    state.cleanups = [];
    return state.results.length;
  };

  // Browser testharness.js installs these as global properties so test files can
  // shadow them with their own lexical declarations.
  window.__wpt = state;
  window.add_cleanup = add_cleanup;
  window.test = test;
  window.async_test = async_test;
  window.promise_test = promise_test;
  window.setup = setup;
  window.promise_setup = promise_setup;
  window.done = done;
  window.step_timeout = step_timeout;
  window.format_value = format_value;
  window.same_value = same_value;
  window.assert_true = assert_true;
  window.assert_false = assert_false;
  window.assert_equals = assert_equals;
  window.assert_not_equals = assert_not_equals;
  window.assert_array_equals = assert_array_equals;
  window.assert_in_array = assert_in_array;
  window.assert_approx_equals = assert_approx_equals;
  window.assert_array_approx_equals = assert_array_approx_equals;
  window.assert_greater_than = assert_greater_than;
  window.assert_less_than = assert_less_than;
  window.assert_greater_than_equal = assert_greater_than_equal;
  window.assert_less_than_equal = assert_less_than_equal;
  window.assert_between_inclusive = assert_between_inclusive;
  window.assert_between_exclusive = assert_between_exclusive;
  window.assert_regexp_match = assert_regexp_match;
  window.assert_own_property = assert_own_property;
  window.assert_not_own_property = assert_not_own_property;
  window.assert_class_string = assert_class_string;
  window.assert_exists = assert_exists;
  window.assert_inherits = assert_inherits;
  window.assert_idl_attribute = assert_idl_attribute;
  window.assert_readonly = assert_readonly;
  window.assert_throws_js = assert_throws_js;
  window.assert_throws_exactly = assert_throws_exactly;
  window.promise_rejects_js = promise_rejects_js;
  window.promise_rejects_exactly = promise_rejects_exactly;
  window.assert_throws_dom = assert_throws_dom;
  window.assert_unreached = assert_unreached;
  window.assert_implements = assert_implements;
  window.assert_implements_optional = assert_implements_optional;
  window.test_driver_internal = test_driver_internal;
  window.test_driver = test_driver;
})();
