//! One game at a time with the same saves ("Saves" in docs/PC_SYSTEM.md).
//!
//! Two would each write what they know over what the other one wrote, and what was played in one of them would be gone. A second one starts easily: for
//! some seconds the first shows nothing yet. So each has a file in the player's folder open that nobody else can open meanwhile. Windows closes it when
//! the process ends, whichever way it does, and then it is gone.
use std::fs::File;
use std::os::windows::fs::OpenOptionsExt as _;
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION};
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE;
use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow};

/// The game before this one may just be about to end. It is waited for so long if it has no window (any more), and so long once its window is in front.
const ENDS: [Duration; 2] = [Duration::from_secs(16), Duration::from_secs(3)];

/// Waits until nobody else plays with what is in this folder: yes. From then on nobody else gets a yes for as long as this process lives. No: another one
/// does, and its window is in front now. An error: another one does, and has none.
pub fn alone(data: &Path) -> Result<bool, String> {
    static HELD: OnceLock<File> = OnceLock::new();
    let (began, mut shown) = (Instant::now(), None::<Instant>);
    loop {
        let why = match taken(data) {
            Ok(file) => {
                let _ = HELD.set(file);
                return Ok(true);
            }
            Err(e) => e,
        };
        // (Access is denied to one that is just going away.)
        let somebody = [ERROR_SHARING_VIOLATION, ERROR_ACCESS_DENIED].map(|e| Some(e as i32)).contains(&why.raw_os_error());
        let (since, lasts) = shown.map_or((began, ENDS[0]), |at| (at, ENDS[1]));
        let over = since.elapsed() >= lasts;
        if !somebody || over && why.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) {
            // (That has nothing to do with another game, and is no reason not to play.)
            tracing::warn!("nobody can say whether the game runs already: {}: {why}", data.display());
            return Ok(true);
        }
        if over {
            return if shown.is_some() { Ok(false) } else { Err("it is running already".into()) };
        }
        if shown.is_none() && show_the_other() {
            shown = Some(Instant::now());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The file nobody else can have meanwhile.
fn taken(data: &Path) -> std::io::Result<File> {
    File::options().write(true).create(true).truncate(true).share_mode(0).custom_flags(FILE_FLAG_DELETE_ON_CLOSE).open(data.join("playing"))
}

/// The window of the one that runs comes to the front. Whether it has one.
fn show_the_other() -> bool {
    /// (The engine's own name for its window.)
    const CLASS: &str = "sgaWindowClass\0";
    let class: Vec<u16> = CLASS.encode_utf16().collect();
    // SAFETY: a name with its end, and plain calls about a window that may be gone at any time.
    unsafe {
        let window = FindWindowW(class.as_ptr(), std::ptr::null());
        if window.is_null() {
            return false;
        }
        if IsIconic(window) != 0 {
            ShowWindow(window, SW_RESTORE);
        }
        SetForegroundWindow(window);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_at_a_time_and_nothing_stays_behind() {
        let folder = std::env::temp_dir().join(format!("hustler-alone-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let first = taken(&folder).unwrap();
        assert_eq!(taken(&folder).unwrap_err().raw_os_error(), Some(ERROR_SHARING_VIOLATION as i32), "two at a time");
        // Somebody who comes while the first one is about to end waits for that.
        let ends = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(first);
        });
        let began = Instant::now();
        assert_eq!(alone(&folder), Ok(true));
        assert!(began.elapsed() >= Duration::from_millis(200));
        ends.join().unwrap();
        // This process has it until it ends.
        assert!(taken(&folder).is_err());
        // A folder that is not there, or cannot be written to, is no reason not to play.
        assert_eq!(alone(&folder.join("nobody made this")), Ok(true));

        let another = folder.join("another");
        std::fs::create_dir(&another).unwrap();
        drop(taken(&another).unwrap());
        assert_eq!(std::fs::read_dir(&another).unwrap().count(), 0);
        // (The file in the first one goes with this process, and the folder stays: it is one of the system's for such things.)
        std::fs::remove_dir(another).unwrap();
    }
}
