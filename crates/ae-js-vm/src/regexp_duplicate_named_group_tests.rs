use super::{Realm, VmError, test_config};

fn realm() -> Result<Realm, VmError> {
    Realm::with_config(test_config())
}

#[test]
fn groups_object_collapses_duplicate_names_in_source_order() -> Result<(), VmError> {
    // ECMA-262 §22.2.7.1: a name shared by duplicate groups keeps a single
    // property, in first-occurrence order, holding the value of the
    // capture that participated (the duplicate-named-groups proposal).
    let mut realm = realm()?;
    assert_eq!(
        realm
            .eval(
                "var three = /(?:(?<x>a)|(?<y>a)(?<x>b))(?:(?<z>c)|(?<z>d))/.exec('abc');
                 var two = /(?:(?<x>a)|(?<y>a)(?<x>b))(?:(?<z>c)|(?<z>d))/.exec('ad');
                 [three.groups.x, three.groups.y, three.groups.z,
                  Object.keys(three.groups).join('/'),
                  two.groups.x, String(two.groups.y), two.groups.z,
                  Object.keys(two.groups).join('/')].join('|')"
            )?
            .value,
        "b|a|c|x/y/z|a|undefined|d|x/y/z"
    );
    Ok(())
}

#[test]
fn indices_groups_collapse_duplicate_names() -> Result<(), VmError> {
    let mut realm = realm()?;
    assert_eq!(
        realm
            .eval(
                "var m = /(?:(?<x>a)|(?<y>a)(?<x>b))(?:(?<z>c)|(?<z>d))/d.exec('abc');
                 var n = /(?:(?<x>a)|(?<y>a)(?<x>b))(?:(?<z>c)|(?<z>d))/d.exec('ad');
                 [m.indices.groups.x.join(), m.indices.groups.y.join(),
                  m.indices.groups.z.join(), Object.keys(m.indices.groups).join('/'),
                  n.indices.groups.x.join(), String(n.indices.groups.y),
                  n.indices.groups.z.join()].join('|')"
            )?
            .value,
        "1,2|0,1|2,3|x/y/z|0,1|undefined|1,2"
    );
    Ok(())
}

#[test]
fn replacement_reads_the_participating_duplicate_capture() -> Result<(), VmError> {
    let mut realm = realm()?;
    assert_eq!(
        realm
            .eval(
                "'ab'.replace(/(?<x>a)|(?<x>b)/, '[$<x>][$1][$2]') + '|' +
                 'ba'.replace(/(?<x>a)|(?<x>b)/, '[$<x>][$1][$2]') + '|' +
                 'abxab'.replaceAll(/(?<x>a)|(?<x>b)/g, '[$<x>]')"
            )?
            .value,
        "[a][a][]b|[b][][b]a|[a][b]x[a][b]"
    );
    Ok(())
}
