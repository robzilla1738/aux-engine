use std::io::Write;

use ae_js_vm::Realm;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut realm = Realm::new()?;
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for path in std::env::args().skip(1) {
        let source = std::fs::read_to_string(&path)?;
        match realm.eval(&source) {
            Ok(outcome) => writeln!(out, "{path}: ok {} ({})", outcome.value, outcome.type_of)?,
            Err(err) => {
                writeln!(out, "{path}: {err}")?;
                return Ok(());
            }
        }
    }
    writeln!(out, "done")?;
    Ok(())
}
