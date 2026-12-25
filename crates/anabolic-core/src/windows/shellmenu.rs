// Anabolic (https://github.com/RaptorTwentyOne/Anabolic)
// Copyright (c) 2026 Coşkun Bağrıaçık. SPDX-License-Identifier: MIT OR Apache-2.0
// Reading this to reuse it? You may: keep this notice with what you take,
// and say it comes from Anabolic. That is all the license asks.

//! Explorer's right-click menu, in the manner of LockHunter: "Who is using
//! this?" on files and folders, "What fills this folder?" on folders and
//! drives. Verbs under the user's own Classes key (no administrator
//! needed, nothing machine-wide); on Windows 11 they are under "Show more
//! options". Each runs Anabolic with --locks or --space and the path.
//!
//! An entry that runs a program that is gone does nothing when chosen, so
//! the menu is kept pointing at an Anabolic that is there: a start points
//! it at itself (the app decides when), and the installer takes it out as
//! it removes Anabolic.

use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, HKEY_USERS};

use crate::reg;

/// Class, verb, what the menu says, the option, the path placeholder.
const VERBS: [(&str, &str, &str, &str, &str); 5] = [
    (
        "*",
        "AnabolicLocks",
        "Who is using this? (Anabolic)",
        "--locks",
        "%1",
    ),
    (
        "Directory",
        "AnabolicLocks",
        "Who is using this folder? (Anabolic)",
        "--locks",
        "%1",
    ),
    (
        "Directory",
        "AnabolicSpace",
        "What fills this folder? (Anabolic)",
        "--space",
        "%1",
    ),
    (
        r"Directory\Background",
        "AnabolicSpace",
        "What fills this folder? (Anabolic)",
        "--space",
        "%V",
    ),
    (
        "Drive",
        "AnabolicSpace",
        "What fills this drive? (Anabolic)",
        "--space",
        "%1",
    ),
];

const CLASSES: &str = r"Software\Classes";

fn key(base: &str, class: &str, verb: &str) -> String {
    format!(r"{base}\{class}\shell\{verb}")
}

fn register_at(base: &str, exe: &str) -> Result<(), String> {
    for (class, verb, label, option, placeholder) in VERBS {
        let k = key(base, class, verb);
        reg::set_text(HKEY_CURRENT_USER, &k, "MUIVerb", label)?;
        reg::set_text(HKEY_CURRENT_USER, &k, "Icon", &format!("\"{exe}\",0"))?;
        reg::set_text(
            HKEY_CURRENT_USER,
            &format!(r"{k}\command"),
            "",
            &format!("\"{exe}\" {option} \"{placeholder}\""),
        )?;
    }
    Ok(())
}

fn unregister_at(root: HKEY, base: &str) -> Result<(), String> {
    for (class, verb, ..) in VERBS {
        reg::delete_key(root, &key(base, class, verb))?;
    }
    Ok(())
}

/// The program the menu runs now, when it is there.
fn registered_at(root: HKEY, base: &str) -> Option<String> {
    let (class, verb, ..) = VERBS[0];
    let command = reg::text_at(root, &format!(r"{}\command", key(base, class, verb)), "")?;
    command
        .strip_prefix('"')
        .and_then(|c| c.split('"').next())
        .map(str::to_string)
}

/// Takes the verbs under `base` out when it is `exe` they run: a menu that
/// runs another copy of Anabolic is that copy's.
fn forget_at(root: HKEY, base: &str, exe: &str) -> bool {
    registered_at(root, base).is_some_and(|runs| runs.eq_ignore_ascii_case(exe))
        && unregister_at(root, base).is_ok()
}

/// Puts the verbs in Explorer's menu, running `exe`.
pub fn register(exe: &str) -> Result<(), String> {
    register_at(CLASSES, exe)
}

pub fn unregister() -> Result<(), String> {
    unregister_at(HKEY_CURRENT_USER, CLASSES)
}

pub fn registered() -> Option<String> {
    registered_at(HKEY_CURRENT_USER, CLASSES)
}

/// Takes the menu that runs `exe` away from everyone whose part of the
/// registry is loaded (who is signed in), and says from how many. The
/// installer does this as it removes Anabolic, running as the system: no
/// menu is left with entries that start a file that is gone.
pub fn forget_everyone(exe: &str) -> usize {
    let Some(users) = reg::open(HKEY_USERS, "", false) else {
        return 0;
    };
    reg::subkeys(&users)
        .iter()
        // Each account is there twice: its classes are under the first too.
        .filter(|sid| !sid.ends_with("_Classes"))
        .filter(|sid| forget_at(HKEY_USERS, &format!(r"{sid}\{CLASSES}"), exe))
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn puts_the_verbs_in_and_takes_them_out() {
        let base = format!(r"Software\Anabolic-test-{}", crate::random_hex(4));
        register_at(&base, r"C:\Tools\anabolic.exe").unwrap();
        assert_eq!(
            registered_at(HKEY_CURRENT_USER, &base).as_deref(),
            Some(r"C:\Tools\anabolic.exe")
        );
        let command = reg::text_at(
            HKEY_CURRENT_USER,
            &format!(r"{base}\Directory\Background\shell\AnabolicSpace\command"),
            "",
        );
        assert_eq!(
            command.as_deref(),
            Some(r#""C:\Tools\anabolic.exe" --space "%V""#)
        );
        unregister_at(HKEY_CURRENT_USER, &base).unwrap();
        assert!(registered_at(HKEY_CURRENT_USER, &base).is_none());
        reg::delete_key(HKEY_CURRENT_USER, &base).unwrap();
    }

    #[test]
    fn a_removed_anabolic_takes_its_menu_along_and_no_other() {
        let base = format!(r"Software\Anabolic-test-{}", crate::random_hex(4));
        register_at(&base, r"C:\Tools\anabolic.exe").unwrap();
        // Another copy's menu stays.
        assert!(!forget_at(
            HKEY_CURRENT_USER,
            &base,
            r"C:\Program Files\Anabolic\anabolic.exe"
        ));
        assert!(registered_at(HKEY_CURRENT_USER, &base).is_some());
        // Its own goes, however the path is written.
        assert!(forget_at(
            HKEY_CURRENT_USER,
            &base,
            r"c:\tools\ANABOLIC.EXE"
        ));
        assert!(registered_at(HKEY_CURRENT_USER, &base).is_none());
        assert!(!forget_at(
            HKEY_CURRENT_USER,
            &base,
            r"C:\Tools\anabolic.exe"
        ));
        reg::delete_key(HKEY_CURRENT_USER, &base).unwrap();
        // Everyone signed in is looked at, and nobody's menu runs this.
        assert_eq!(forget_everyone(r"C:\Nowhere\anabolic-test.exe"), 0);
    }
}
