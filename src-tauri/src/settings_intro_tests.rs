use super::{acknowledge_intro_file, seed_pending, Settings, SettingsIo};
use std::fs;

fn prepare_intro_file(path: &std::path::Path, review: &std::path::Path) -> anyhow::Result<bool> {
    super::prepare_intro_file(path, review, &mut SettingsIo::default())
}

#[test]
fn panel_intro_failed_initial_creation_survives_cache_start_and_later_settings_writes() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("settings.json");
    let blocked = path.with_extension("json.tmp");
    let mut io = SettingsIo { unseeded: true };
    fs::create_dir(&blocked).unwrap();
    assert!(seed_pending(&path, &mut io).is_err());
    assert!(io.unseeded && !path.exists());
    fs::write(path.with_file_name("cache.db"), b"started").unwrap();
    let prefs = super::load_for_update(&path, io.unseeded).unwrap();
    assert_eq!(prefs.panel_intro_v1.as_deref(), Some("pending"));
    fs::remove_dir(&blocked).unwrap();
    seed_pending(&path, &mut io).unwrap();
    assert!(!io.unseeded);
    assert!(prepare_intro_file(&path, &temp.path().join("review.sqlite")).unwrap());
    acknowledge_intro_file(&path).unwrap();
    // A profile created outside this process while the seed was blocked
    // retains ownership of its state.
    io.unseeded = true;
    fs::write(&path, b"{}").unwrap();
    seed_pending(&path, &mut io).unwrap();
    assert!(!io.unseeded);
    assert!(acknowledge_intro_file(&path).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "{}");
}

#[test]
fn panel_intro_survives_quiet_start_and_preserves_later_preferences() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("profile/settings.json");
    let review = temp.path().join("data/review.sqlite");
    assert!(prepare_intro_file(&path, &review).unwrap());
    fs::write(path.with_file_name("cache.db"), b"existing").unwrap();
    let mut prefs: Settings = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    prefs.panel_pinned = Some(true);
    prefs.auto_fetch_on_show = Some(false);
    prefs.pinned_repos.push("C:/work".into());
    let mut updated = serde_json::to_value(prefs).unwrap();
    updated["newer_key"] = "keep".into();
    fs::write(&path, serde_json::to_vec(&updated).unwrap()).unwrap();
    assert!(prepare_intro_file(&path, &review).unwrap());
    acknowledge_intro_file(&path).unwrap();
    updated["panel_intro_v1"] = "seen".into();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&fs::read(&path).unwrap()).unwrap(),
        updated
    );
    assert!(!prepare_intro_file(&path, &review).unwrap());
    assert!(acknowledge_intro_file(&path).is_err());
}

#[test]
fn panel_intro_never_reclassifies_upgrades_or_damaged_profiles() {
    for old in [
        "cache.db",
        "review.sqlite",
        "settings.json.bak",
        "settings.json.tmp",
    ] {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("settings.json");
        fs::write(temp.path().join(old), b"existing").unwrap();
        assert!(!prepare_intro_file(&path, &temp.path().join("review.sqlite")).unwrap());
        assert!(!path.exists());
    }
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("settings.json");
    let review = temp.path().join("review.sqlite");
    for bytes in ["{}", r#"{"panel_intro_v1":"future"}"#, "{bad"] {
        fs::write(&path, bytes).unwrap();
        assert!(!prepare_intro_file(&path, &review).unwrap_or(false));
        assert!(acknowledge_intro_file(&path).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), bytes);
    }
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(prepare_intro_file(&path, &review).is_err());
    assert!(acknowledge_intro_file(&path).is_err());
}

#[test]
fn panel_intro_failed_write_can_be_acknowledged_on_next_summon() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("settings.json");
    let review = temp.path().join("review.sqlite");
    assert!(prepare_intro_file(&path, &review).unwrap());
    let blocked = path.with_extension("json.tmp");
    fs::create_dir(&blocked).unwrap();
    assert!(acknowledge_intro_file(&path).is_err());
    assert!(prepare_intro_file(&path, &review).unwrap());
    fs::remove_dir(&blocked).unwrap();
    acknowledge_intro_file(&path).unwrap();
    assert!(!prepare_intro_file(&path, &review).unwrap());
}
