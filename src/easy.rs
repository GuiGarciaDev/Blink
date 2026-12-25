//! Ways to open Blink without looking for the file: a desktop icon, Windows search, and starting with Windows.
//! Each one is an ordinary Windows shortcut in the user's own folders, so no installer or admin rights are needed.
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use windows::{
    Win32::{
        System::{
            Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IPersistFile, STGM_READ},
            Registry::{HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RegDeleteKeyValueW, RegGetValueW},
        },
        UI::Shell::*,
    },
    core::{Interface, PCWSTR, w},
};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Way {
    Desktop,
    Search,
    Startup,
}

pub const ALL: [Way; 3] = [Way::Desktop, Way::Search, Way::Startup];
const FILE: &str = "Blink.lnk";
/// Written inside our shortcuts, so another app's "Blink" is never changed or deleted.
const MARK: &str = "Blink screen sharing";
/// Start quietly near the clock.
pub const QUIET: &str = "--startup";
/// Where Windows keeps what the user turned off in Task Manager's list of startup apps.
const SWITCHED_OFF: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\StartupFolder");

/// Where the shortcuts go: the user's folders, or a stand-in for tests.
#[derive(Clone)]
pub enum Place {
    Real,
    Test(PathBuf),
}

impl Place {
    fn file(&self, way: Way) -> Result<PathBuf> {
        let dir = match self {
            Place::Test(d) => d.join(format!("{way:?}")),
            Place::Real => {
                let id = match way {
                    Way::Desktop => FOLDERID_Desktop,
                    Way::Search => FOLDERID_Programs,
                    Way::Startup => FOLDERID_Startup,
                };
                unsafe {
                    let p = SHGetKnownFolderPath(&id, KF_FLAG_DEFAULT, None)?;
                    let s = p.to_string();
                    CoTaskMemFree(Some(p.0 as _));
                    PathBuf::from(s?)
                }
            }
        };
        Ok(dir.join(FILE))
    }

    /// Which ways are on. Looks at the files, because the user can delete them too.
    pub fn on(&self) -> [bool; 3] {
        ALL.map(|w| {
            let ours = self.file(w).is_ok_and(|f| target(&f).is_some());
            ours && !(w == Way::Startup && matches!(self, Place::Real) && switched_off())
        })
    }

    pub fn set(&self, way: Way, on: bool) -> Result<()> {
        let file = self.file(way)?;
        if file.exists() && target(&file).is_none() {
            bail!("Something else called Blink is already there.");
        }
        if !on {
            return if file.exists() { std::fs::remove_file(&file).context("Windows didn't let Blink remove it.") } else { Ok(()) };
        }
        write(&file, &std::env::current_exe()?, way).context("Windows didn't let Blink add it.")?;
        if way == Way::Startup && matches!(self, Place::Real) {
            // Turned off in Task Manager earlier, but wanted again now.
            let _ = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, SWITCHED_OFF, w!("Blink.lnk")) };
        }
        Ok(())
    }

    /// After Blink.exe was moved or replaced by a newer download, makes the shortcuts open this one.
    pub fn follow(&self) {
        let Ok(exe) = std::env::current_exe() else { return };
        for way in ALL {
            if let Ok(f) = self.file(way) && let Some(t) = target(&f) && !same(&t, &exe) {
                crate::log!("easy: {way:?} now opens this copy: {:?}", write(&f, &exe, way).is_ok());
            }
        }
    }
}

fn same(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

fn wide(p: &Path) -> windows::core::HSTRING {
    windows::core::HSTRING::from(p.as_os_str())
}

/// What a shortcut opens, if it's one of ours.
fn target(file: &Path) -> Option<PathBuf> {
    if !file.exists() {
        return None;
    }
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        link.cast::<IPersistFile>().ok()?.Load(&wide(file), STGM_READ).ok()?;
        let mut b = [0u16; 1024];
        let text = |b: &[u16]| String::from_utf16_lossy(&b[..b.iter().position(|c| *c == 0).unwrap_or(b.len())]);
        link.GetDescription(&mut b).ok()?;
        if text(&b) != MARK {
            return None;
        }
        b.fill(0);
        link.GetPath(&mut b, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32).ok()?;
        Some(text(&b).into())
    }
}

fn write(file: &Path, exe: &Path, way: Way) -> Result<()> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&wide(exe))?;
        link.SetDescription(&windows::core::HSTRING::from(MARK))?;
        link.SetIconLocation(&wide(exe), 0)?;
        if let Some(d) = exe.parent() {
            link.SetWorkingDirectory(&wide(d))?;
        }
        if way == Way::Startup {
            link.SetArguments(&windows::core::HSTRING::from(QUIET))?;
        }
        link.cast::<IPersistFile>()?.Save(&wide(file), true)?;
    }
    Ok(())
}

/// The first byte is odd when the user turned it off.
fn switched_off() -> bool {
    let mut b = [0u8; 12];
    let mut n = b.len() as u32;
    let r = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, SWITCHED_OFF, w!("Blink.lnk"), RRF_RT_REG_BINARY, None, Some(b.as_mut_ptr() as _), Some(&mut n))
    };
    r.is_ok() && b[0] & 1 == 1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(name: &str) -> (Place, PathBuf) {
        let _ = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED) };
        let d = std::env::temp_dir().join(format!("blink-easy-{name}-{}", std::process::id()));
        for w in ALL {
            std::fs::create_dir_all(d.join(format!("{w:?}"))).unwrap();
        }
        (Place::Test(d.clone()), d)
    }

    #[test]
    fn turns_on_follows_and_turns_off() {
        let (p, d) = place("ways");
        assert_eq!(p.on(), [false; 3]);
        for w in ALL {
            p.set(w, true).unwrap();
        }
        assert_eq!(p.on(), [true; 3]);
        // As if Blink.exe had been somewhere else before.
        let f = p.file(Way::Search).unwrap();
        write(&f, Path::new(r"C:\old\Blink.exe"), Way::Search).unwrap();
        p.follow();
        assert!(same(&target(&f).unwrap(), &std::env::current_exe().unwrap()));
        p.set(Way::Desktop, false).unwrap();
        assert_eq!(p.on(), [false, true, true]);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn leaves_other_apps_alone() {
        let (p, d) = place("other");
        let f = p.file(Way::Desktop).unwrap();
        std::fs::write(&f, "not ours").unwrap();
        p.follow();
        assert!(p.set(Way::Desktop, true).is_err() && p.set(Way::Desktop, false).is_err());
        assert_eq!(p.on(), [false; 3]);
        assert_eq!(std::fs::read(&f).unwrap(), b"not ours");
        let _ = std::fs::remove_dir_all(d);
    }
}
