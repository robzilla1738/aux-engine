//! A Tier 2 region that stops mid-function hands one register back to the
//! interpreter, so it may not be the only one the rest of the code reads.

use ae_jit::{eval_tier1_programs_report, tier2_regions};
use ae_js_vm::Realm;
use ae_js_vm::jit::Tier1Options;

type Test = Result<(), Box<dyn std::error::Error>>;

/// Runs `source` with every Tier 2 region installed and returns `String(out)`.
fn run_tier2(source: &str) -> Result<String, Box<dyn std::error::Error>> {
    let (programs, _) = tier2_regions(source)?;
    let mut realm = Realm::new()?;
    eval_tier1_programs_report(programs, &mut realm, source, Tier1Options::default()).outcome?;
    Ok(realm.eval("String(out)")?.value)
}

#[test]
fn the_old_value_of_a_postfix_step_survives_a_region() -> Test {
    for (source, expected) in [
        ("var x = 1; var out = x++;", "1"),
        ("var x = 1; var out = x--;", "1"),
        ("var x = 1; var o = {}; o[x++] = 'v'; var out = o[1];", "v"),
        ("var x = 1; var o = {[x++]: 'v'}; var out = o[1];", "v"),
        (
            "var x = 1; class C { [x++] = 'v'; } var out = new C()[1];",
            "v",
        ),
        ("var x = 1.5; var out = x++ + ':' + x;", "1.5:2.5"),
    ] {
        assert_eq!(run_tier2(source)?, expected, "{source}");
    }
    Ok(())
}
