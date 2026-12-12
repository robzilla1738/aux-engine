//! Shaping, fallback, line breaking, bidi, and system discovery.

use ae_text::{
    BaseDirection, BidiParams, FontQuery, FontSet, TextError, UnicodeBidi, builtin_face,
    discover_system_fonts, line_break_opportunities, resolved_levels, shape_text,
};

fn query(families: &[&str], size: f64) -> FontQuery {
    FontQuery {
        families: families.iter().map(|name| (*name).to_owned()).collect(),
        size_px: size,
        ..FontQuery::default()
    }
}

fn fonts() -> Result<FontSet, String> {
    Ok(FontSet::new(vec![
        builtin_face().map_err(|err| err.to_string())?,
    ]))
}

fn near(actual: f64, expected: f64) -> bool {
    (actual - expected).abs() <= 0.01
}

#[test]
fn builtin_a_is_glyph_34() -> Result<(), String> {
    let fonts = fonts()?;
    let shaped =
        shape_text("A", &query(&["Aux Mono"], 20.0), &fonts).map_err(|err| err.to_string())?;
    let glyph = shaped
        .clusters
        .first()
        .and_then(|cluster| cluster.glyphs.first())
        .ok_or("missing A glyph")?;
    if glyph.glyph_id != 34 || glyph.missing {
        return Err(format!(
            "glyph {} missing {}",
            glyph.glyph_id, glyph.missing
        ));
    }
    if !near(glyph.advance, 20.0) {
        return Err(format!("advance {}", glyph.advance));
    }
    Ok(())
}

#[test]
fn ab_advances_one_em() -> Result<(), String> {
    let fonts = fonts()?;
    let shaped =
        shape_text("AB", &query(&["Aux Mono"], 20.0), &fonts).map_err(|err| err.to_string())?;
    if shaped.clusters.len() != 2 {
        return Err(format!("{} clusters", shaped.clusters.len()));
    }
    for cluster in &shaped.clusters {
        if cluster.missing || !near(cluster.advance, 20.0) {
            return Err(format!(
                "cluster advance {} missing {}",
                cluster.advance, cluster.missing
            ));
        }
    }
    Ok(())
}

#[test]
fn missing_hebrew_is_kept() -> Result<(), String> {
    let fonts = fonts()?;
    let shaped =
        shape_text("א", &query(&["Aux Mono"], 20.0), &fonts).map_err(|err| err.to_string())?;
    let cluster = shaped.clusters.first().ok_or("dropped cluster")?;
    if !cluster.missing || cluster.advance.abs() <= 0.01 {
        return Err(format!(
            "missing {} advance {}",
            cluster.missing, cluster.advance
        ));
    }
    Ok(())
}

#[test]
fn fallback_uses_aux_mono() -> Result<(), String> {
    let fonts = fonts()?;
    let shaped = shape_text("A", &query(&["Missing", "Aux Mono"], 20.0), &fonts)
        .map_err(|err| err.to_string())?;
    let cluster = shaped.clusters.first().ok_or("no cluster")?;
    if cluster.missing {
        return Err("fallback dropped Aux Mono".to_owned());
    }
    let only = shape_text("A", &query(&["Nope"], 20.0), &fonts).map_err(|err| err.to_string())?;
    let glyph = only
        .clusters
        .first()
        .and_then(|cluster| cluster.glyphs.first())
        .ok_or("no glyph")?;
    if glyph.glyph_id != 34 || glyph.missing {
        return Err("unnamed family did not use the only face".to_owned());
    }
    Ok(())
}

#[test]
fn hello_world_breaks_before_the_second_word() {
    let offsets = line_break_opportunities("Hello World");
    assert!(offsets.contains(&6), "{offsets:?}");
}

#[test]
fn bidi_levels_match_uax9() {
    let ltr = BidiParams {
        base: BaseDirection::Ltr,
        unicode_bidi: UnicodeBidi::Normal,
    };
    let rtl = BidiParams {
        base: BaseDirection::Rtl,
        unicode_bidi: UnicodeBidi::Normal,
    };
    assert_eq!(resolved_levels("ab", ltr), vec![0, 0]);
    assert_eq!(resolved_levels("א", ltr), vec![1]);
    assert_eq!(resolved_levels("א", rtl), vec![1]);
    assert_eq!(resolved_levels("aאb", ltr), vec![0, 1, 0]);
    assert_eq!(resolved_levels("אa", rtl), vec![1, 2]);
    assert_eq!(resolved_levels("א12", ltr), vec![1, 2, 2]);
    let override_ltr = BidiParams {
        base: BaseDirection::Ltr,
        unicode_bidi: UnicodeBidi::Override,
    };
    // UAX #9 X5: LRO embeds at the least even level above the paragraph level.
    // From level 0 that is 2. The override forces class L, so I1 leaves both at 2.
    assert_eq!(resolved_levels("ab", override_ltr), vec![2, 2]);
}

#[test]
fn system_discovery_parses_a_face() -> Result<(), String> {
    match discover_system_fonts() {
        Ok(faces) => {
            if !cfg!(target_vendor = "apple") {
                return Err("non-apple discovery returned faces".to_owned());
            }
            let mut picks = Vec::new();
            for face in &faces {
                let name = face.family.to_ascii_lowercase();
                if name == "menlo" || name == "monaco" || name == "helvetica" || name == "arial" {
                    picks.push(face);
                    if picks.len() == 3 {
                        break;
                    }
                }
            }
            if picks.is_empty() {
                picks.extend(faces.iter().take(3));
            }
            if picks.iter().any(|face| face.load().is_ok()) {
                Ok(())
            } else {
                Err("sampled system faces did not parse".to_owned())
            }
        }
        Err(TextError::DiscoveryUnavailable) => {
            if cfg!(target_vendor = "apple") {
                Err("Core Text discovery unavailable".to_owned())
            } else {
                Ok(())
            }
        }
        Err(err) => Err(err.to_string()),
    }
}

#[test]
fn deterministic_families_use_the_selected_faces_real_advances() -> Result<(), TextError> {
    let set = FontSet::builtin()?;
    for (names, family, advances) in [
        (&[][..], "Aux Sans", [4.0, 6.0, 12.0]),
        (&["missing", "sans-serif"][..], "Aux Sans", [4.0, 6.0, 12.0]),
        (&["Aux Sans", "Aux Mono"][..], "Aux Sans", [4.0, 6.0, 12.0]),
        (&["missing", "monospace"][..], "Aux Mono", [20.0; 3]),
        (&["ui-monospace"][..], "Aux Mono", [20.0; 3]),
    ] {
        let requested = query(names, 20.0);
        let face = set.match_family(&requested).ok_or(TextError::InvalidFont)?;
        assert_eq!(set.get(face).map(ae_text::Face::family), Some(family));
        let shaped = shape_text("i W", &requested, &set)?;
        assert_eq!(shaped.clusters.len(), advances.len());
        for (cluster, expected) in shaped.clusters.iter().zip(advances) {
            assert_eq!(cluster.face_index, face);
            assert!(!cluster.missing);
            assert!(near(cluster.advance, expected), "{family} {cluster:?}");
        }
    }
    Ok(())
}
