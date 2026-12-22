//! Regression tests for dense array fast paths and lazy `RegExp` statics (`JS-01`).
//!
//! Spec: ECMA-262 §23.1.3 (`Array.prototype`), §22.2.7.2 (`RegExpBuiltinExec`),
//! and §B.2.4 (`RegExp` legacy static properties).

use ae_js_vm::{Realm, VmError};

fn eval(source: &str) -> Result<String, VmError> {
    let mut realm = Realm::new()?;
    Ok(realm.eval(source)?.value)
}

#[test]
fn dense_array_methods_handle_holes_boundaries_and_mutations() -> Result<(), VmError> {
    let value = eval(
        "var a = [1, 2, 3];
         var s1 = a.shift();
         var u1 = a.unshift(10, 20);
         var sp1 = a.splice(0, 1);
         var sp2 = a.splice(1, 2, 99, 100, 101);
         var sl = a.slice(1, 3);
         var cc = a.concat([7, 8], 9);
         var idx = cc.indexOf(100);
         var miss = cc.indexOf(999);
         var hole = [1, , 3];
         var hShift = hole.shift();
         var hLen = hole.length;
         var h0 = (0 in hole);
         var h1 = (1 in hole);
         var trailing = new Array(4);
         trailing[0] = 'x';
         var tShift = trailing.shift();
         var tLen = trailing.length;
         var spGap = new Array(4);
         spGap[0] = 'a';
         var gRemoved = spGap.splice(2, 1, 'z');
         [s1, u1, sp1.join(','), sp2.join(','), a.join(','), sl.join(','), cc.join(','), idx, miss, hShift, hLen, h0, h1, tShift, tLen, gRemoved.length, spGap.length, spGap[0], spGap[2]].join('|');",
    )?;
    assert_eq!(
        value,
        "1|4|10|2,3|20,99,100,101|99,100|20,99,100,101,7,8,9|2|-1|1|2|false|true|x|3|1|4|a|z"
    );
    Ok(())
}

#[test]
fn array_fast_paths_bail_out_for_proto_indices_getters_and_non_writable_slots()
-> Result<(), VmError> {
    let proto_value = eval(
        "var out = [];
         Array.prototype[1] = 999;
         try {
           var a = [1, , 3];
           out.push(a.shift());
           out.push(a.join(','));
           var b = [10, , 30];
           out.push(b.indexOf(999));
           out.push(b.slice(0, 3).join(','));
           out.push(b.concat([40]).join(','));
           var c = [5, , 7];
           c.unshift(4);
           out.push(c.join(','));
           var d = [8, , 10];
           out.push(d.splice(0, 2).join(','));
           out.push(d.join(','));
         } finally {
           delete Array.prototype[1];
         }
         out.join('|');",
    )?;
    assert_eq!(
        proto_value,
        "1|999,3|1|10,999,30|10,999,30,40|4,5,999,7|8,999|10"
    );

    let special_value = eval(
        "var ro = [1, 2, 3];
         Object.defineProperty(ro, 1, { writable: false });
         var threwRo = false;
         try { ro.shift(); } catch (e) { threwRo = e instanceof TypeError; }
         var roLen = [1, 2];
         Object.defineProperty(roLen, 'length', { writable: false });
         var threwLen = false;
         try { roLen.shift(); } catch (e) { threwLen = e instanceof TypeError; }
         var hits = 0;
         var sets = [];
         var acc = [1, 2, 3];
         Object.defineProperty(acc, 0, {
           get: function () { hits++; return 42; },
           set: function (v) { sets.push(v); },
           configurable: true
         });
         var got = acc.shift();
         var accRo = [1, 2, 3];
         var roHits = 0;
         Object.defineProperty(accRo, 0, {
           get: function () { roHits++; return 7; },
           configurable: true
         });
         var threwAccRo = false;
         try { accRo.shift(); } catch (e) { threwAccRo = e instanceof TypeError; }
         [threwRo, threwLen, hits, sets.join(','), got, acc.length, roHits, threwAccRo].join('|');",
    )?;
    assert_eq!(special_value, "true|true|1|2|42|2|1|true");

    let non_ext = eval(
        "function threwTypeError(fn) {
           try { fn(); return false; } catch (e) { return e instanceof TypeError; }
         }
         var u = [1, 2];
         Object.preventExtensions(u);
         var sp = [1, 2];
         Object.preventExtensions(sp);
         var shHole = [1, , 3];
         Object.preventExtensions(shHole);
         var shDense = [1, 2];
         Object.preventExtensions(shDense);
         var shifted = shDense.shift();
         [
           threwTypeError(function () { u.unshift(0); }),
           threwTypeError(function () { sp.splice(0, 0, 0); }),
           threwTypeError(function () { shHole.shift(); }),
           shifted,
           shDense.join(',')
         ].join('|');",
    )?;
    assert_eq!(non_ext, "true|true|true|1|2");
    Ok(())
}

#[test]
fn lazy_regexp_statics_match_spec_and_survive_snapshot_restore() -> Result<(), VmError> {
    let mut realm = Realm::new()?;
    let result = realm.eval(
        "var text = 'prefix-' + 'item123-'.repeat(8) + 'suffix';
         var re = /item(\\d+)/g;
         var m1 = re.exec(text);
         var m2 = re.exec(text);
         var sameInput = (m2.input === text);
         var before = [RegExp.$1, RegExp.lastMatch, RegExp.lastParen, RegExp.leftContext.length, RegExp.rightContext.length].join('|');
         RegExp.input = 'override';
         var afterOverride = [RegExp.input, RegExp.$1].join('|');
         var m3 = re.exec(text);
         var afterNext = [RegExp.input === text, m3[1]].join('|');
         [sameInput, before, afterOverride, afterNext].join('||');",
    )?;
    assert_eq!(
        result.value,
        "true||123|item123|123|15|55||override|123||true|123"
    );

    // Snapshot before reading `$1` / `leftContext` / `rightContext` of the latest match.
    realm.eval("var r2 = /(foo)(bar)/; r2.exec('zzfoobarww');")?;
    let snap = realm.snapshot()?;
    let mut restored = Realm::new()?;
    restored.restore(&snap)?;
    let check = restored.eval(
        "[RegExp.$1, RegExp.$2, RegExp.input, RegExp.lastMatch, RegExp.lastParen, RegExp.leftContext, RegExp.rightContext].join('|');",
    )?;
    assert_eq!(check.value, "foo|bar|zzfoobarww|foobar|bar|zz|ww");
    Ok(())
}

#[test]
fn regexp_exec_and_array_shift_scale_linearly() -> Result<(), VmError> {
    // Generous regression guard: quadratic regressions at 20k shift or 12k regex exec
    // blow far past a few seconds, while linear paths finish in milliseconds.
    let result = eval(
        "var arr = [];
         for (var i = 0; i < 10000; i++) arr.push(i);
         var sum = 0;
         while (arr.length > 0) sum += arr.shift();
         var text = new Array(8000).fill('item123 ').join('');
         var re = /item(\\d+)/g;
         var count = 0;
         var m;
         while ((m = re.exec(text)) !== null) count += m[1].length;
         sum + ':' + count;",
    )?;
    assert_eq!(result, "49995000:24000");
    Ok(())
}

#[test]
fn regexp_exec_roots_subject_across_last_index_setter_and_gc() -> Result<(), VmError> {
    let result = eval(
        "var ok = 0;
         var re = /\\S+/g;
         var junk = [];
         for (var j = 0; j < 8000; j++) {
           var s = String.fromCharCode(65 + (j % 26));
           if (s.replace(re, 'x') === 'x') ok++;
           if ((j & 31) === 0) junk.push({ j: j, s: 'pad-' + j });
         }
         var custom = /abc/g;
         custom.lastIndex = {
           valueOf: function () {
             for (var i = 0; i < 64; i++) junk.push({ i: i, s: 'val-' + i });
             return 0;
           }
         };
         var subject = 'zz-' + 'abc'.repeat(30) + '-ww';
         var m = custom.exec(subject);
         ok + ':' + (m !== null && m.input === subject) + ':' + RegExp.$1 + ':' + (RegExp.input === subject);",
    )?;
    assert_eq!(result, "8000:true::true");
    Ok(())
}
