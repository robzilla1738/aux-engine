#[cfg(test)]
mod tests {
    use crate::{Realm, VmError, test_config};

    fn realm() -> Result<Realm, VmError> {
        Realm::with_config(test_config())
    }

    fn eval(realm: &mut Realm, source: &str) -> Result<String, VmError> {
        Ok(realm.eval(source)?.value)
    }

    #[test]
    fn proxy_observable_dense_moves_consume_fuel() -> Result<(), VmError> {
        let mut realm = realm()?;
        realm.set_instruction_fuel(500);
        let outcome = eval(
            &mut realm,
            "Array.prototype.shift.call(new Proxy({length: 10000}, {}))",
        );
        assert!(
            matches!(outcome, Err(error) if error.to_string().contains("instruction fuel exhausted"))
        );
        Ok(())
    }

    #[test]
    fn proxy_observable_bound_constructor_realm() -> Result<(), VmError> {
        let result = eval(
            &mut realm()?,
            r"
            const rev = Proxy.revocable(function(){}, {});
            const bound = rev.proxy.bind(null);
            rev.revoke();
            try { Reflect.construct(function(){}, [], bound); }
            catch (e) { e.name; }
        ",
        )?;
        assert_eq!(result, "TypeError");
        Ok(())
    }

    #[test]
    fn reverse_swaps_sparse_writable_properties_without_deleting_them() -> Result<(), VmError> {
        let result = eval(
            &mut realm()?,
            r#"
            const obj = {length: 65537, 65536: 2};
            Object.defineProperty(obj, 0, {value: 1, writable: true});
            Array.prototype.reverse.call(obj);
            [obj[0], obj[65536]].join(",");
        "#,
        )?;
        assert_eq!(result, "2,1");
        Ok(())
    }

    #[test]
    fn proxy_observable_descriptor_defaults() -> Result<(), VmError> {
        let result = eval(
            &mut realm()?,
            r#"
            const proxy = new Proxy({x: 42}, {
                getOwnPropertyDescriptor() { return {configurable: true}; }
            });
            const d = Object.getOwnPropertyDescriptor(proxy, "x");
            [String(d.value), d.writable, d.enumerable, d.configurable].join(",");
        "#,
        )?;
        assert_eq!(result, "undefined,false,false,true");
        Ok(())
    }

    #[test]
    fn proxy_observable_own_keys_order() -> Result<(), VmError> {
        let result = eval(
            &mut realm()?,
            r#"
            const log = [];
            const inner = new Proxy({}, {
                isExtensible() { log.push("extensible"); return true; },
                ownKeys() { log.push("keys"); return []; }
            });
            Reflect.ownKeys(new Proxy(inner, {ownKeys() { return []; }}));
            const keys = {0: "x", 1: "x", get 2() { log.push("read"); return "z"; }, length: 3};
            try { Reflect.ownKeys(new Proxy({}, {ownKeys() { return keys; }})); }
            catch (e) { log.push(e.name); }
            log.join(",");
        "#,
        )?;
        assert_eq!(result, "extensible,keys,read,TypeError");
        Ok(())
    }

    #[test]
    fn proxy_observable_array_operations() -> Result<(), VmError> {
        let result = eval(
            &mut realm()?,
            r#"
            const log = [];
            const proxy = new Proxy([1,,3,4], {
                has(t, k) { log.push("has" + k); return k in t; },
                deleteProperty(t, k) { log.push("del" + k); return delete t[k]; }
            });
            log.push(proxy.join("-"));
            proxy.shift();
            proxy.splice(0, 2);
            log.push(proxy.join("-"));
            log.join(",");
        "#,
        )?;
        assert_eq!(
            result,
            "1--3-4,has1,del0,has2,has3,del3,has0,has1,has2,del2,del1,4"
        );
        Ok(())
    }

    #[test]
    fn proxy_observable_splice_length_and_coercion() -> Result<(), VmError> {
        let result = eval(
            &mut realm()?,
            r#"
            let calls = 0;
            const count = {valueOf() { calls++; return 1; }};
            [1, 2].splice(0, count);
            const obj = new Proxy({length: 4294967297, 4294967296: 7}, {});
            const out = Array.prototype.splice.call(obj, 4294967296, 1);
            [calls, out[0], obj.length].join(",");
        "#,
        )?;
        assert_eq!(result, "1,7,4294967296");
        Ok(())
    }

    #[test]
    fn proxy_observable_array_copy_and_search() -> Result<(), VmError> {
        let result = eval(
            &mut realm()?,
            r#"
            let reads = 0;
            const obj = new Proxy({
                __proto__: {4294967296: 7},
                get length() { reads++; return 4294967297; }
            }, {});
            const slice = Array.prototype.slice.call(obj, -1);
            const copy = Array.prototype.toSpliced.call(obj, 0, 4294967295);
            const found = Array.prototype.includes.call(obj, 7, -1);
            const hole = Array.prototype.includes.call({length: 4294967297, 4294967296: 7}, undefined, -1);
            [reads, slice[0], 0 in copy, copy[1], found, hole].join(",");
        "#,
        )?;
        assert_eq!(result, "3,7,true,7,true,false");
        Ok(())
    }

    /// Longest-mode padding is an iterator drained once per input. An infinite
    /// generator's yield backedge scavenges; the drained values and the later
    /// steps must still be the moved objects.
    #[test]
    fn iterator_zip_longest_infinite_padding_survives_minor_gc() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = eval(
            &mut realm,
            r#"
            var numbers = {
              *[Symbol.iterator]() {
                var i = 0;
                while (true) yield 100 + i++;
              }
            };
            var it = Iterator.zip([[1, 2, 3, 4], [5], [6, 7]], {
              mode: "longest",
              padding: numbers
            });
            var steps = [];
            var step;
            do {
              step = it.next();
              steps.push(step.done ? "done" : step.value.join(","));
            } while (!step.done);
            steps.join("|");
            "#,
        )?;
        assert_eq!(value, "1,5,6|2,101,7|3,101,102|4,101,102|done");
        Ok(())
    }

    /// `Object.groupBy` keys through `ToPropertyKey` and closes the source
    /// iterator only for abrupt callback or key-coercion completions
    /// (ECMA-262 §7.3.35).
    #[test]
    fn object_group_by_keeps_symbol_keys_and_closes_on_abrupt_key() -> Result<(), VmError> {
        let mut realm = realm()?;
        let value = eval(
            &mut realm,
            r#"
            var s = Symbol("k");
            var grouped = Object.groupBy([10, 20, 30], function (value) {
              return value === 30 ? "30" : s;
            });
            var symbolGroup = grouped[s].join(",");
            var stringGroup = grouped["30"].join(",");
            var own = Reflect.ownKeys(grouped);
            var symbolKey = own.length === 2 && (own[0] === s || own[1] === s);
            var nullProto = Object.getPrototypeOf(grouped) === null;
            var primitive = Object.groupBy([3], function () {
              return { [Symbol.toPrimitive]() { return s; } };
            });
            var primitiveHit = primitive[s][0] === 3;
            var numeric = Object.groupBy([1, 2], function (value, index) {
              return index === 0 ? 7 : "7";
            });
            var numericSame = numeric[7].join(",") === "1,2";
            var mapHit = Map.groupBy([1], function () { return s; }).get(s)[0] === 1;
            function source(flag) {
              return {
                [Symbol.iterator]() {
                  var n = 0;
                  return {
                    next() {
                      if (flag === "next") throw new TypeError("next");
                      n += 1;
                      return { value: n, done: n > 1 };
                    },
                    return() {
                      if (flag === "throw") closedOnThrow = true;
                      if (flag === "key") closedOnKey = true;
                      if (flag === "done") closedOnDone = true;
                      if (flag === "next") closedOnNext = true;
                      return { done: true };
                    }
                  };
                }
              };
            }
            var closedOnThrow = false, threw = false;
            try { Object.groupBy(source("throw"), function () { throw new TypeError("cb"); }); }
            catch (e) { threw = e instanceof TypeError; }
            var closedOnKey = false, keyThrew = false;
            try {
              Object.groupBy(source("key"), function () {
                return { toString() { throw new TypeError("key"); }, valueOf() { throw new TypeError("key"); } };
              });
            } catch (e) { keyThrew = e instanceof TypeError; }
            var closedOnDone = false;
            Object.groupBy(source("done"), function () { return "a"; });
            var closedOnNext = false, nextThrew = false;
            try { Object.groupBy(source("next"), function () { return "a"; }); }
            catch (e) { nextThrew = e instanceof TypeError; }
            [
              symbolGroup, stringGroup, symbolKey, nullProto, primitiveHit,
              numericSame, mapHit, closedOnThrow, threw, closedOnKey, keyThrew,
              closedOnDone, closedOnNext, nextThrew
            ].join("|")
            "#,
        )?;
        assert_eq!(
            value,
            "10,20|30|true|true|true|true|true|true|true|true|true|false|false|true"
        );
        Ok(())
    }
}
