// SPDX-License-Identifier: GPL-3.0-or-later

//! The two things the app asks of the system that Rust calls unsafe (D221): giving the
//! memory it has freed back to the kernel, and telling the Vulkan loader, before anything
//! has asked it, not to load the drivers this computer cannot use.
//!
//! Nothing else belongs here. The workspace forbids unsafe code, and this crate is the
//! exception so that the exception is one file that can be read in a sitting.

use std::path::Path;

/// Gives the memory the C library holds free back to the kernel, and says whether there was
/// any to give.
///
/// glibc keeps what is freed: it hands back only what is free at the top of a heap, and what
/// lies under a block still in use stays resident until the process ends. After Settings has
/// closed that was 12 of the app's 35 MB (D128, D221). It takes a millisecond or a few, longer
/// where the machine has swapped the heap out, and the next allocation that wants such a page
/// gets it back from the kernel. Does nothing where the C library is not glibc.
#[allow(unsafe_code)]
pub fn give_back() -> bool {
    #[cfg(target_env = "gnu")]
    {
        // SAFETY: `malloc_trim` takes a number and no pointer. It touches only what the
        // allocator holds free, under the allocator's own locks, and glibc documents it as
        // safe to call from any thread at any time. Allocated memory stays where it is.
        unsafe { libc::malloc_trim(0) == 1 }
    }
    #[cfg(not(target_env = "gnu"))]
    {
        false
    }
}

/// The Vulkan loader's variable for drivers it is not to load.
pub const DISABLE_DRIVERS: &str = "VK_LOADER_DRIVERS_DISABLE";

/// Lavapipe, which draws on the processor, and RADV, which drives AMD's cards. Both link
/// LLVM, which the loader then keeps mapped though neither is used.
const UNUSED_ON_INTEL: &str = "*lvp*,*radeon*";

/// Variables by which somebody has said how this process is to draw. With any of them set,
/// nothing is changed.
const SAID_BY: [&str; 5] = [
    DISABLE_DRIVERS,
    "VK_LOADER_DRIVERS_SELECT",
    "VK_DRIVER_FILES",
    "VK_ICD_FILENAMES",
    "GSK_RENDERER",
];

/// The PCI vendor of Intel's graphics, as `/sys` writes it.
const INTEL: &str = "0x8086";

/// What [`skip_unused_drivers`] found, and so what it did. Only [`Drivers::Skipped`] means
/// the environment was changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drivers {
    /// Every card is Intel's: [`DISABLE_DRIVERS`] was set.
    Skipped,
    /// The environment already says how to draw, and is left as it is.
    AsTheEnvironmentSays,
    /// A card that is not Intel's, or whose vendor could not be read.
    NotAllIntel,
    /// No card was found.
    NoCard,
    /// Another thread was running, so the environment was no longer this one's to change.
    TooLate,
}

/// What to do about drivers, given the vendor of each card, `None` for one that could not be
/// read, and whether the environment already says how to draw.
///
/// Intel alone and nothing else: RADV would do no harm to skip beside an NVIDIA card either,
/// but nobody has measured that.
fn choose(vendors: &[Option<String>], said: bool) -> Drivers {
    if said {
        Drivers::AsTheEnvironmentSays
    } else if vendors.is_empty() {
        Drivers::NoCard
    } else if vendors.iter().all(|vendor| vendor.as_deref() == Some(INTEL)) {
        Drivers::Skipped
    } else {
        Drivers::NotAllIntel
    }
}

/// The vendor of every card under `drm`, which is `/sys/class/drm`: of every entry named
/// `card` and a number. The others there are the cards' connectors, `card1-eDP-1`, and the
/// render nodes.
fn vendors(drm: &Path) -> Vec<Option<String>> {
    let Ok(entries) = std::fs::read_dir(drm) else { return Vec::new() };
    entries
        .filter_map(|entry| {
            // An entry that cannot be listed could be a card of any make.
            let Ok(entry) = entry else { return Some(None) };
            let name = entry.file_name();
            let number = name.to_str()?.strip_prefix("card")?;
            if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            let vendor = std::fs::read_to_string(entry.path().join("device/vendor"));
            Some(vendor.ok().map(|vendor| vendor.trim().to_owned()))
        })
        .collect()
}

/// Whether this is the only thread of the process.
fn alone() -> bool {
    std::fs::read_dir("/proc/self/task").is_ok_and(|threads| threads.count() == 1)
}

/// On a computer with Intel's graphics and no other, keeps the Vulkan loader from loading the
/// drivers for AMD's cards and for the processor, and with them LLVM (D221). The app then
/// holds 2 to 4 MB less of its own and tens of MB less of libraries, and its first window is
/// ready sooner.
///
/// To be called first in `main`: the loader reads the variable when GTK first asks it for a
/// device, and a process may only change its environment while it has one thread. Called
/// any later it changes nothing and says [`Drivers::TooLate`].
///
/// The variable is inherited by every program this process starts. Whoever starts one has to
/// take it away again when the answer here was [`Drivers::Skipped`].
///
/// One of them is not the app's to start: GStreamer's plugin scanner, and on a native install
/// what it finds goes into a registry that all of the user's GStreamer programs read. A
/// registry this process rebuilt has no element for the software Vulkan sink,
/// `vulkandevice1sink` on an Intel laptop, and keeps none until it is next rebuilt, because
/// the variable is not one that makes the Vulkan plugin look again. Intel's own elements are
/// there as before.
#[allow(unsafe_code)]
pub fn skip_unused_drivers() -> Drivers {
    let said = SAID_BY.iter().any(|name| std::env::var_os(name).is_some());
    let choice = choose(&vendors(Path::new("/sys/class/drm")), said);
    if choice != Drivers::Skipped {
        return choice;
    }
    if !alone() {
        return Drivers::TooLate;
    }
    // SAFETY: writing the environment is unsound while another thread may be reading it,
    // which C code does without Rust's lock. `alone` has just found this thread to be the
    // only one of the process, and only this thread could start another, which it does not
    // between that look and this line.
    unsafe { std::env::set_var(DISABLE_DRIVERS, UNUSED_ON_INTEL) };
    choice
}

#[cfg(test)]
// A failing assertion should panic, so expect() is the right tool here.
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    fn cards(vendors: &[&str]) -> Vec<Option<String>> {
        vendors.iter().map(|vendor| Some((*vendor).to_owned())).collect()
    }

    #[test]
    fn drivers_are_skipped_only_where_every_card_is_intels() {
        assert_eq!(choose(&cards(&["0x8086"]), false), Drivers::Skipped);
        assert_eq!(choose(&cards(&["0x8086", "0x8086"]), false), Drivers::Skipped);
        // Intel beside AMD, which RADV drives, and beside NVIDIA.
        assert_eq!(choose(&cards(&["0x8086", "0x1002"]), false), Drivers::NotAllIntel);
        assert_eq!(choose(&cards(&["0x10de", "0x8086"]), false), Drivers::NotAllIntel);
        assert_eq!(choose(&cards(&["0x1002"]), false), Drivers::NotAllIntel);
        // A virtual machine's card, which only lavapipe may be able to draw for.
        assert_eq!(choose(&cards(&["0x1af4"]), false), Drivers::NotAllIntel);
        assert_eq!(choose(&[], false), Drivers::NoCard);
        let unreadable = [Some("0x8086".to_owned()), None];
        assert_eq!(choose(&unreadable, false), Drivers::NotAllIntel);
        assert_eq!(choose(&[None], false), Drivers::NotAllIntel);
    }

    #[test]
    fn an_environment_that_says_how_to_draw_is_left_as_it_is() {
        assert_eq!(choose(&cards(&["0x8086"]), true), Drivers::AsTheEnvironmentSays);
        assert_eq!(choose(&[], true), Drivers::AsTheEnvironmentSays);
    }

    /// `/sys/class/drm` as this laptop has it: the card, its connectors, its render node and
    /// a file.
    #[test]
    fn only_the_cards_are_asked_for_their_vendor() {
        let drm = tempfile::tempdir().expect("tempdir");
        let add = |name: &str, vendor: Option<&str>| {
            let device = drm.path().join(name).join("device");
            std::fs::create_dir_all(&device).expect("a directory");
            if let Some(vendor) = vendor {
                std::fs::write(device.join("vendor"), vendor).expect("a vendor");
            }
        };
        add("card1", Some("0x8086\n"));
        add("card1-eDP-1", None);
        add("card1-DP-1", None);
        add("renderD128", Some("0x1002\n"));
        std::fs::write(drm.path().join("version"), "drm 1.1.0").expect("a file");
        assert_eq!(vendors(drm.path()), cards(&["0x8086"]));
        // A second card with no vendor to read, as one that is not a PCI device has none.
        add("card12", None);
        let mut found = vendors(drm.path());
        found.sort();
        assert_eq!(found, [None, Some("0x8086".to_owned())]);
        assert_eq!(choose(&found, false), Drivers::NotAllIntel);
    }

    #[test]
    fn a_missing_sys_directory_is_no_card() {
        let drm = tempfile::tempdir().expect("tempdir");
        assert_eq!(vendors(&drm.path().join("nowhere")), Vec::<Option<String>>::new());
    }

    /// With a second thread, whatever the cards of the computer the test runs on, the
    /// environment is not written.
    #[test]
    fn the_environment_is_not_changed_while_another_thread_runs() {
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let other = std::thread::spawn(move || stopped.recv());
        let before = std::env::var_os(DISABLE_DRIVERS);
        assert_ne!(skip_unused_drivers(), Drivers::Skipped);
        assert_eq!(std::env::var_os(DISABLE_DRIVERS), before);
        drop(stop);
        let _ = other.join();
    }

    /// Blocks too small to be mapped on their own, freed under one that stays: what only a
    /// trim gives back.
    #[cfg(target_env = "gnu")]
    #[test]
    fn freed_memory_is_given_back() {
        let blocks: Vec<Vec<u8>> = (0..256).map(|_| vec![1; 32 * 1024]).collect();
        let kept = vec![1_u8; 32 * 1024];
        drop(std::hint::black_box(blocks));
        assert!(give_back());
        assert_eq!(std::hint::black_box(&kept)[0], 1);
    }
}
