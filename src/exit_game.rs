//! The pause menu's Exit Game, ported from [skuza-oss/vodka#2857] (which
//! ported it from ReVIctory, and that from gamingwithhomie/larp#613; all
//! GPL-3.0-or-later).
//!
//! On retail build 1.0.2.1 (`b99f876b`, RVAs from preferred base
//! `0x140000000`):
//!
//! - **Quit, not reload.** The title's Game page has an Exit item, a "Quit
//!   Game" warning, and a `StateDispatchScriptEvent` that sends the scripts
//!   `EXIT_GAME`. A console has nowhere to quit to, so there the scripts load
//!   the last save again. Slot 8 of that state's vtable hands the event's
//!   hash (`state + 0x20`) to the script event manager; this mod puts its own
//!   function there, which ends the title for `EXIT_GAME` and calls the
//!   title's function for every other event (Store, Photo Mode, New Game).
//! - **Shown.** The pause menu builds the Game page with
//!   `SetExitGameVisible(this, visible)` (`0x142356cc5: call 0x1423ad380`),
//!   which is 0 on this build. The call is redirected through a thunk that
//!   makes the flag 1.
//!
//! The quit path is installed first and the item is shown only when it is:
//! shown without it, Exit Game would reload the last save. Every byte is
//! checked before anything is written; anything unexpected leaves the title
//! alone. `LARP_EXIT_GAME=0` leaves both to the title.
//!
//! [skuza-oss/vodka#2857]: https://github.com/skuza-oss/vodka/pull/2857

use core::mem::transmute;
use core::slice;
use core::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

use crate::notify::say;
use crate::patch::{self, PatchError};

/// Slot 8 of `StateDispatchScriptEvent`'s vtable (RVA).
pub const SLOT_AT: usize = 0x062f_1010;
/// The enter function the slot must hold (RVA, `0x1427dd320`).
pub const ENTER_AT: usize = 0x027d_d320;
/// push rsi; push rdi; sub rsp, 38h; lea rdi, [rsp+20h].
pub const ENTER_PROLOGUE: [u8; 11] =
    [0x56, 0x57, 0x48, 0x83, 0xEC, 0x38, 0x48, 0x8D, 0x7C, 0x24, 0x20];

/// Where the state keeps the event's hash.
pub const HASH_AT: usize = 0x20;
/// `joaat("exit_game")` (RAGE hashes are lower-case).
pub const EXIT_GAME: u32 = 0xF352_993A;

/// `0x142356cbf: mov rcx, rsi ; mov edx, r14d`, then the call below.
pub const SHOW_SETUP_AT: usize = 0x0235_6cbf;
pub const SHOW_SETUP: [u8; 6] = [0x48, 0x89, 0xF1, 0x44, 0x89, 0xF2];
/// `0x142356cc5: call SetExitGameVisible`.
pub const SHOW_CALL_SITE: usize = SHOW_SETUP_AT + SHOW_SETUP.len();
pub const SET_EXIT_GAME_VISIBLE: usize = 0x023a_d380;

/// The enter function (1.0.2.1, `0x1427dd320`) reads only `rcx` (the state)
/// and returns what the script event dispatch it ends with returns (`eax`:
/// 1 once the event is queued), so the whole of `rax` is passed back.
type Enter = unsafe extern "system" fn(*mut u8) -> usize;
type End = extern "system" fn();
/// What the enter function returns for an event it has dealt with.
const HANDLED: usize = 1;

/// The function the slot held (0: not hooked).
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
/// What ends the title (0: not hooked).
static END: AtomicUsize = AtomicUsize::new(0);
/// 0 = not tried, 1 = installing, 2 = installed, 3 = failed.
static STATE: AtomicU8 = AtomicU8::new(0);

/// Installs the hooks once for the title image at `base`. Its caller has
/// already checked that the image is the supported build.
pub fn install_once(base: usize) {
    if STATE.compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire).is_err() {
        return;
    }
    // SAFETY: `base` is the mapped image the caller matched.
    if let Some(size) = unsafe { crate::image::size_of_image(base) } {
        crate::end::remember_image(base, size);
    }
    // SAFETY: the image check read these entries from the mapped image, and
    // the title has not started (mods load before it).
    match unsafe { install(base) } {
        Ok(true) => {
            STATE.store(2, Ordering::Release);
            say("Exit Game: shown under Pause > Game and ends the title.");
        }
        Ok(false) => {
            STATE.store(2, Ordering::Release);
            say("Exit Game: ends the title, but could not be shown.");
        }
        Err(PatchError::IncompleteRollback) => {
            STATE.store(3, Ordering::Release);
            say("Exit Game: install failed and rollback was incomplete; restart without this mod.");
        }
        Err(_) => {
            STATE.store(3, Ordering::Release);
            say("Exit Game: this title build is not the one supported; no changes made.");
        }
    }
}

/// Installs the quit path, then (only if it is in place) shows the item.
/// `Ok(true)`: both; `Ok(false)`: quit only.
unsafe fn install(base: usize) -> Result<bool, PatchError> {
    // The quit path first: shown without it, Exit Game would reload the
    // last save.
    // SAFETY: inside the image the caller matched.
    let slot = unsafe { Slot::prepare(base + SLOT_AT, base + ENTER_AT, &ENTER_PROLOGUE) }?;
    ORIGINAL.store(slot.held, Ordering::Release);
    END.store(end as End as usize, Ordering::Release);
    slot.commit(entered as Enter as usize)?;

    // Then the item.
    // SAFETY: inside the mapped image.
    let setup =
        unsafe { slice::from_raw_parts((base + SHOW_SETUP_AT) as *const u8, SHOW_SETUP.len()) };
    if setup != SHOW_SETUP {
        return Ok(false);
    }
    // SAFETY: mapped code, and no title thread runs yet.
    let shown = unsafe { patch::redirect_call(base + SHOW_CALL_SITE, base + SET_EXIT_GAME_VISIBLE, 1) };
    Ok(shown.is_ok())
}

/// A checked vtable slot, ready to take the replacement.
struct Slot {
    at: usize,
    /// What the slot holds: the enter function.
    held: usize,
}

impl Slot {
    /// Checks that the slot at `at` holds `enter` and that the function there
    /// starts with `prologue`. Changes nothing.
    ///
    /// # Safety
    /// `at` and `enter` are inside a mapped image.
    unsafe fn prepare(at: usize, enter: usize, prologue: &[u8]) -> Result<Self, PatchError> {
        // SAFETY: the caller's mapped slot and code.
        let (held, found) = unsafe {
            (
                (at as *const usize).read_unaligned(),
                slice::from_raw_parts(enter as *const u8, prologue.len()),
            )
        };
        if held != enter || found != prologue {
            return Err(PatchError::OtherCode);
        }
        Ok(Self { at, held })
    }

    /// Writes `new` over the slot.
    fn commit(&self, new: usize) -> Result<(), PatchError> {
        // SAFETY: `prepare` checked the slot, and no title thread runs yet.
        unsafe { patch::replace_pointer(self.at, self.held, new) }
    }
}

/// Slot 8 of the state's vtable: ends the title for `EXIT_GAME`, and calls
/// the title's function for every other event, passing back what it returns.
unsafe extern "system" fn entered(state: *mut u8) -> usize {
    // SAFETY: the title calls slot 8 with its state object, which holds the
    // event's hash at `HASH_AT`.
    let hash = unsafe { (state.add(HASH_AT) as *const u32).read_unaligned() };
    if hash == EXIT_GAME {
        let end = END.load(Ordering::Acquire);
        if end != 0 {
            // SAFETY: what `install` stored, a function of that signature.
            unsafe { transmute::<usize, End>(end)() };
            return HANDLED;
        }
    }
    let original = ORIGINAL.load(Ordering::Acquire);
    // SAFETY: the function the slot held, called as the title would have.
    unsafe { transmute::<usize, Enter>(original)(state) }
}

/// Ends the title as its window's close button does.
extern "system" fn end() {
    crate::end::end_title();
}

/// On unless `LARP_EXIT_GAME=0` (spaces around it ignored), as in the PR.
pub fn wanted(value: Option<&str>) -> bool {
    value.map(str::trim) != Some("0")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    /// `joaat` (RAGE's lower-case Jenkins one-at-a-time), as the title hashes
    /// event names.
    fn joaat(s: &str) -> u32 {
        let mut h = 0u32;
        for b in s.bytes() {
            h = h.wrapping_add(u32::from(b));
            h = h.wrapping_add(h << 10);
            h ^= h >> 6;
        }
        h = h.wrapping_add(h << 3);
        h ^= h >> 11;
        h.wrapping_add(h << 15)
    }

    #[test]
    fn the_event_hash_is_joaat_of_the_lower_case_name() {
        assert_eq!(joaat("exit_game"), EXIT_GAME);
    }

    #[test]
    fn the_switch_is_on_unless_asked_off() {
        assert!(wanted(None));
        assert!(wanted(Some("1")));
        assert!(wanted(Some("no")));
        assert!(!wanted(Some("0")));
        assert!(!wanted(Some(" 0 ")));
    }

    /// A small synthetic image with a vtable slot at 0x100 and the enter
    /// function (and its prologue) at 0x200.
    const SMALL_SLOT: usize = 0x100;
    const SMALL_ENTER: usize = 0x200;

    fn small_image() -> Vec<u8> {
        let mut image = vec![0u8; 0x400];
        let base = image.as_ptr() as usize;
        image[SMALL_SLOT..SMALL_SLOT + 8].copy_from_slice(&(base + SMALL_ENTER).to_le_bytes());
        image[SMALL_ENTER..SMALL_ENTER + ENTER_PROLOGUE.len()]
            .copy_from_slice(&ENTER_PROLOGUE);
        image
    }

    /// The slot is patched, and the pointer it held is kept as the original.
    #[test]
    fn the_slot_is_patched_to_the_hook() {
        let image = small_image();
        let base = image.as_ptr() as usize;
        // SAFETY: a synthetic image no thread runs.
        let slot = unsafe { Slot::prepare(base + SMALL_SLOT, base + SMALL_ENTER, &ENTER_PROLOGUE) };
        let slot = slot.unwrap();
        assert_eq!(slot.held, base + SMALL_ENTER);
        slot.commit(entered as Enter as usize).unwrap();
        // SAFETY: inside the small image.
        assert_eq!(
            unsafe { (image.as_ptr().add(SMALL_SLOT) as *const usize).read_unaligned() },
            entered as Enter as usize
        );
    }

    /// Another function at the slot, or another prologue: left alone.
    #[test]
    fn another_build_is_left_alone() {
        let mut image = small_image();
        let base = image.as_ptr() as usize;
        image[SMALL_SLOT..SMALL_SLOT + 8].copy_from_slice(&0u64.to_le_bytes());
        // SAFETY: a synthetic image no thread runs.
        assert!(unsafe { Slot::prepare(base + SMALL_SLOT, base + SMALL_ENTER, &ENTER_PROLOGUE) }.is_err());
        assert_eq!(image[SMALL_SLOT..SMALL_SLOT + 8], [0; 8]);

        // The slot holds it, but the prologue is not the expected one.
        let mut image = small_image();
        let base = image.as_ptr() as usize;
        image[SMALL_ENTER] ^= 0xFF;
        // SAFETY: as above.
        assert!(unsafe { Slot::prepare(base + SMALL_SLOT, base + SMALL_ENTER, &ENTER_PROLOGUE) }.is_err());
        // SAFETY: inside the small image.
        assert_eq!(
            unsafe { (image.as_ptr().add(SMALL_SLOT) as *const usize).read_unaligned() },
            base + SMALL_ENTER,
            "the slot is untouched"
        );
    }

    static END_CALLED: AtomicU32 = AtomicU32::new(0);
    static ORIGINAL_CALLED: AtomicU32 = AtomicU32::new(0);

    extern "system" fn counting_end() {
        END_CALLED.fetch_add(1, Ordering::SeqCst);
    }

    /// What the stand-in for the title's enter function returns.
    const ORIGINAL_RESULT: usize = 0x5EED;

    unsafe extern "system" fn counting_original(_: *mut u8) -> usize {
        ORIGINAL_CALLED.fetch_add(1, Ordering::SeqCst);
        ORIGINAL_RESULT
    }

    /// `EXIT_GAME` ends the title, and every other event reaches the
    /// function the slot held.
    #[test]
    fn exit_game_ends_the_title_and_other_events_reach_the_title() {
        ORIGINAL.store(counting_original as Enter as usize, Ordering::Release);
        // The test's own end: the real one would end this process.
        END.store(counting_end as End as usize, Ordering::Release);

        let mut state = [0u8; HASH_AT + 4];
        state[HASH_AT..].copy_from_slice(&EXIT_GAME.to_le_bytes());
        // SAFETY: a state of ours with the hash where the title keeps it.
        assert_eq!(unsafe { entered(state.as_mut_ptr()) }, HANDLED);
        assert_eq!(END_CALLED.load(Ordering::SeqCst), 1);
        assert_eq!(ORIGINAL_CALLED.load(Ordering::SeqCst), 0);

        // Every other event goes to the title's own function, and what it
        // returns comes back.
        state[HASH_AT..].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        // SAFETY: as above.
        assert_eq!(unsafe { entered(state.as_mut_ptr()) }, ORIGINAL_RESULT);
        assert_eq!(END_CALLED.load(Ordering::SeqCst), 1);
        assert_eq!(ORIGINAL_CALLED.load(Ordering::SeqCst), 1);

        // Leave the globals as the real install would.
        ORIGINAL.store(0, Ordering::Release);
        END.store(0, Ordering::Release);
    }
}
