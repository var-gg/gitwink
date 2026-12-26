//! A bare executable path is not proof that a human opened the app.
//! Keep initial process argv separate from the updater's replay argv.
use tauri::utils::Env;

const BACKGROUND: &str = "--background";
const SHOW: &str = "--show-panel";

pub(crate) fn restart_env() -> Env {
    let mut env = Env::default();
    // The Tauri updater and restart() both replay managed Env. The CLI,
    // first process and single-instance plugin read real std::env::args.
    env.args_os.truncate(1);
    env.args_os.push(BACKGROUND.into());
    env
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(super) enum Intent {
    Explicit,
    Ordinary,
    Quiet,
}

pub(super) fn intent(argv: &[String]) -> Intent {
    match argv {
        [_, flag] if flag == SHOW => Intent::Explicit,
        [_] => Intent::Ordinary,
        // A control invocation is handled separately. Unknown flags,
        // conflicting flags, --background and restart are all quiet.
        _ => Intent::Quiet,
    }
}

pub(crate) fn observe() {
    #[cfg(target_os = "macos")]
    // SAFETY: called on the main thread, before the AppKit run loop.
    unsafe {
        gitwink_observe_launch();
    }
}

#[cfg(target_os = "macos")]
extern "C" {
    fn gitwink_observe_launch();
    fn gitwink_foreground_launch() -> bool;
}

#[cfg(target_os = "macos")]
pub(super) fn foreground() -> bool {
    // SAFETY: reads an atomic set by our launch notification observer.
    unsafe { gitwink_foreground_launch() }
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub(super) fn foreground() -> bool {
    false
}

#[cfg(any(target_os = "windows", test))]
fn shortcut_launch(path: &str) -> bool {
    let path = path.replace('/', "\\").to_lowercase();
    path.ends_with(".lnk")
        && !path.contains("\\startup\\")
        && (path.contains("\\start menu\\programs\\")
            || path.contains("\\desktop\\")
            || path.contains("\\user pinned\\taskbar\\"))
}

#[cfg(target_os = "windows")]
pub(super) fn foreground() -> bool {
    use windows::core::Interface;
    use windows::ApplicationModel::{
        Activation::{ActivationKind, LaunchActivatedEventArgs},
        AppInstance,
    };
    use windows::Win32::System::Threading::{
        GetStartupInfoW, STARTF_TITLEISLINKNAME, STARTF_USESHOWWINDOW, STARTUPINFOW,
    };

    let mut info = STARTUPINFOW::default();
    // SAFETY: the OS fills this structure. lpTitle is owned by the OS and
    // used only as a NUL-terminated shortcut name under TITLEISLINKNAME.
    unsafe { GetStartupInfoW(&mut info) };
    if info.dwFlags.contains(STARTF_USESHOWWINDOW)
        && !matches!(info.wShowWindow, 1 | 3 | 5 | 9 | 10)
    {
        return false;
    }

    if crate::store_update::has_package_identity() {
        // Read only once. StartupTask, prelaunch, files, protocols and a
        // missing activation payload are not a foreground Store launch.
        return AppInstance::GetActivatedEventArgs()
            .and_then(|args| {
                if args.Kind()? != ActivationKind::Launch {
                    return Ok(false);
                }
                let launch = args.cast::<LaunchActivatedEventArgs>()?;
                Ok(!launch.PrelaunchActivated()? && launch.Arguments()?.is_empty())
            })
            .unwrap_or(false);
    }
    if !info.dwFlags.contains(STARTF_TITLEISLINKNAME) || info.lpTitle.is_null() {
        return false;
    }
    // SAFETY: see GetStartupInfoW above. Invalid Unicode stays unclassified.
    unsafe { info.lpTitle.to_string() }.is_ok_and(|name| shortcut_launch(&name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_intro_does_not_infer_foreground_from_empty_or_conflicting_argv() {
        let args = |tail: &[&str]| {
            let mut argv = vec!["gitwink.exe".to_string()];
            argv.extend(tail.iter().map(|s| s.to_string()));
            intent(&argv)
        };
        assert_eq!(args(&[]), Intent::Ordinary);
        assert_eq!(args(&[SHOW]), Intent::Explicit);
        for other in [
            vec!["show"],
            vec!["show", "commit"],
            vec![BACKGROUND],
            vec!["--autostart"],
            vec!["--relaunch"],
            vec![SHOW, BACKGROUND],
            vec!["unknown"],
        ] {
            assert_eq!(args(&other), Intent::Quiet);
        }
        let env = restart_env();
        assert_eq!(env.args_os.len(), 2);
        assert_eq!(env.args_os[1], BACKGROUND);
    }

    #[test]
    fn panel_intro_windows_shortcut_excludes_login_and_unknown_links() {
        assert!(shortcut_launch(r"C:\Users\A\Desktop\gitwink.LNK"));
        assert!(shortcut_launch(
            "C:/Start Menu/Programs/Scoop Apps/gitwink.lnk"
        ));
        assert!(shortcut_launch(
            r"C:\Quick Launch\User Pinned\TaskBar\gitwink.lnk"
        ));
        assert!(!shortcut_launch(
            r"C:\Start Menu\Programs\StartUp\gitwink.lnk"
        ));
        assert!(!shortcut_launch(r"C:\Downloads\gitwink.lnk"));
        assert!(!shortcut_launch(r"C:\Desktop\gitwink.exe"));
    }
}
