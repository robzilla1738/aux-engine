//! `[[Set]]` on a view of an immutable buffer: `IntegerIndexedElementSet`
//! reports failure without converting, so sloppy assignment is silent and
//! strict assignment throws (ECMA-262 §10.4.5.5, §13.15.1).

fn eval(source: &str) -> Result<String, Box<dyn std::error::Error>> {
    let mut realm = ae_js_vm::Realm::new()?;
    Ok(realm.eval(source)?.value)
}

// `transferToImmutable` detaches the source buffer, so the view is built over
// the already-immutable result.
const SETUP: &str =
    "var ta = new Uint8Array(new Uint8Array([7, 8, 0, 0]).buffer.transferToImmutable());";

#[test]
fn string_and_number_keys_both_report_failure() -> Result<(), Box<dyn std::error::Error>> {
    // A Number key and the equivalent canonical index string take the same
    // `[[Set]]` branch, so neither converts the value nor writes the store.
    for key in ["1", "0", "10", "-1", "1.5"] {
        let value = eval(&format!(
            "{SETUP}
             var calls = 0;
             var spy = {{ valueOf: function () {{ calls += 1; return 9; }} }};
             var numberKey = isNaN(Number({key})) ? {key} : Number({key});
             var byNumber = Reflect.set(ta, numberKey, spy);
             var byString = Reflect.set(ta, '{key}', spy);
             byNumber + ':' + byString + ':' + calls + ':' + ta[0] + ',' + ta[1];"
        ))?;
        assert_eq!(value, "false:false:0:7,8", "key {key}");
    }
    Ok(())
}

#[test]
fn sloppy_assignment_is_silent_and_strict_assignment_throws()
-> Result<(), Box<dyn std::error::Error>> {
    let sloppy = eval(&format!(
        "{SETUP}
         ta[1] = 42; ta['0'] = 42;
         ta[0] + ',' + ta[1];"
    ))?;
    assert_eq!(sloppy, "7,8");

    let strict = eval(&format!(
        "'use strict';
         {SETUP}
         var caught = [];
         try {{ ta[1] = 42; }} catch (e) {{ caught.push(e instanceof TypeError); }}
         try {{ ta['0'] = 42; }} catch (e) {{ caught.push(e instanceof TypeError); }}
         caught.join(',');"
    ))?;
    assert_eq!(strict, "true,true");
    Ok(())
}

#[test]
fn a_mutable_view_still_writes_through_the_index_path() -> Result<(), Box<dyn std::error::Error>> {
    let value = eval(
        "var buffer = new ArrayBuffer(4);
         var ta = new Uint8Array(buffer);
         ta[0] = 7; ta[1] = 8;
         ta[0] + ',' + ta[1];",
    )?;
    assert_eq!(value, "7,8");
    Ok(())
}
