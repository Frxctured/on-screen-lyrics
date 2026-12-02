//! Update check: asks GitHub for the latest release now and then. It only reports; nothing is installed.
use serde::Deserialize;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

const LATEST: &str = "https://api.github.com/repos/Frxctured/on-screen-lyrics/releases/latest";
const EVERY: Duration = Duration::from_secs(24 * 3600);

/// Mirrors `Settings::check_updates`; the thread reads it at each check because settings change at runtime.
pub static ENABLED: AtomicBool = AtomicBool::new(true);
/// (tag, html_url) of the newest release when it is newer than this build.
pub static FOUND: Mutex<Option<(String, String)>> = Mutex::new(None);

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    html_url: String,
}

/// Parses `v1.2.3` or `1.2.3`; anything else (pre-releases, extra parts) is not a version we compare.
fn parse(v: &str) -> Option<(u32, u32, u32)> {
    let mut it = v.strip_prefix('v').unwrap_or(v).split('.');
    let t = (it.next()?.parse().ok()?, it.next()?.parse().ok()?, it.next()?.parse().ok()?);
    it.next().is_none().then_some(t)
}

pub fn newer(tag: &str, current: &str) -> bool {
    matches!((parse(tag), parse(current)), (Some(t), Some(c)) if t > c)
}

/// Posts `msg` to `hwnd` when a newer release exists. Wakes every minute so switching the setting on takes
/// effect soon; a request is made at most once per `EVERY`.
pub fn spawn(hwnd: isize, msg: u32) {
    std::thread::spawn(move || {
        let mut last: Option<Instant> = None;
        loop {
            if ENABLED.load(Ordering::Relaxed) && last.is_none_or(|t| t.elapsed() >= EVERY) {
                last = Some(Instant::now());
                crate::dlog("update check: GET latest release");
                // Err (network) and Ok(None) (404, no release yet) both mean no update.
                if let Ok(Some(r)) = crate::lyrics::get::<Release>(LATEST, &[], None) {
                    if newer(&r.tag_name, env!("CARGO_PKG_VERSION")) {
                        *FOUND.lock().unwrap() = Some((r.tag_name, r.html_url));
                        unsafe {
                            let _ = PostMessageW(Some(HWND(hwnd as _)), msg, WPARAM(0), LPARAM(0));
                        }
                    }
                }
            }
            std::thread::sleep(Duration::from_secs(60));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_numerically() {
        assert!(newer("v0.3.0", "0.2.1"));
        assert!(newer("0.2.2", "0.2.1"));
        assert!(newer("v0.10.0", "0.9.9")); // not a string comparison
        assert!(newer("v1.0.0", "0.99.99"));
    }

    #[test]
    fn equal_or_older_is_not_newer() {
        assert!(!newer("v0.2.1", "0.2.1"));
        assert!(!newer("v0.2.0", "0.2.1"));
        assert!(!newer("v0.9.9", "0.10.0"));
    }

    #[test]
    fn malformed_tag_is_not_newer() {
        for t in ["", "v", "latest", "v1", "v1.2", "v1.2.3.4", "v1.2.x", "v1.2.3-beta", "vv1.2.3", "v-1.0.0"] {
            assert!(!newer(t, "0.2.1"), "{t}");
        }
    }
}
