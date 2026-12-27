//! An undo that fails is reported and keeps its saved state (FIT=match, the basic TV screen), against a fake xrandr.
//! One test only: it sets PATH for the whole test program.
use rokast_core::capture::Monitor;
use rokast_core::extend;
use rokast_core::fit::{self, Fitter};
use rokast_core::Env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

fn xrandr(bin: &Path, script: &str) {
    let x = bin.join("xrandr");
    fs::write(&x, format!("#!/bin/sh\n{script}\n")).unwrap();
    fs::set_permissions(&x, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn a_failed_undo_is_reported_and_keeps_the_state() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().to_str().unwrap().to_string();
    std::env::set_var("PATH", format!("{dir}:/usr/bin:/bin"));
    let env: Env = [("XDG_RUNTIME_DIR".to_string(), dir)].into();
    let fit_state = r#"{"display":":9","output":"eDP-1","mode":"1920x1200","rate":"60.00"}"#;
    let extend_state =
        r#"{"display":":9","output":"rokast-tv","debugfs":null,"positions":[],"fb":[1920,1200],"notify":null}"#;
    let (fit_file, extend_file) = (fit::state_file(&env), extend::state_file(&env));
    fs::create_dir_all(fit_file.parent().unwrap()).unwrap();
    fs::write(&fit_file, fit_state).unwrap();
    fs::write(&extend_file, extend_state).unwrap();

    xrandr(t.path(), "echo cannot open display >&2; exit 1");
    assert!(fit::recover(&env).unwrap_err().contains("cannot open display"));
    assert!(extend::recover(&env).unwrap_err().contains("cannot open display"));
    assert_eq!(fs::read_to_string(&fit_file).unwrap(), fit_state);
    assert_eq!(fs::read_to_string(&extend_file).unwrap(), extend_state);

    // a new switch does not overwrite what is still to be put back
    xrandr(
        t.path(),
        "[ \"$1\" = --query ] || exit 1\n\
         printf 'eDP-1 connected primary 1920x1080+0+0\\n   1920x1200 60.00 +\\n   1920x1080 60.00*\\n   1280x720 60.00\\n'",
    );
    let mon = Monitor { name: "eDP-1".into(), width: 1920, height: 1080, x: 0, y: 0, primary: true };
    let mut f = Fitter::new("match", ":9", &env).unwrap();
    assert!(f.apply(&mon, 1280, 720, false).unwrap_err().contains("still to be put back"));
    drop(f);
    assert_eq!(fs::read_to_string(&fit_file).unwrap(), fit_state);

    xrandr(t.path(), "exit 0");
    assert_eq!(fit::recover(&env), Ok(true));
    assert_eq!(extend::recover(&env), Ok(true));
    assert!(!fit_file.exists() && !extend_file.exists());
    assert_eq!(fit::recover(&env), Ok(false));
}
