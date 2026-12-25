//! The two writes this mod makes to the mapped title image: a pointer in a
//! vtable slot, and a call site redirected through a thunk.
//!
//! The thunk for a redirected call (`call target` at `site`):
//!
//! ```text
//! mov edx, value          ; the argument the call is changed to make
//! jmp qword ptr [rip+0]    ; the target, reached without touching the stack
//! <target>
//! ```
//!
//! The call pushes its return address as before, the thunk changes one
//! register and continues in the target, and the target returns to the call
//! site. Everything is checked against the image before anything is written,
//! so another build is refused rather than broken.

use core::ffi::c_void;
use core::ptr;
use core::slice;

const MEM_COMMIT: u32 = 0x1000;
const MEM_RESERVE: u32 = 0x2000;
const PAGE_EXECUTE_READ: u32 = 0x20;
const PAGE_EXECUTE_READWRITE: u32 = 0x40;
const PAGE_READWRITE: u32 = 0x04;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> *mut c_void;
    fn VirtualAlloc(
        address: *mut c_void,
        size: usize,
        allocation_type: u32,
        protect: u32,
    ) -> *mut c_void;
    fn VirtualProtect(
        address: *const c_void,
        size: usize,
        new_protect: u32,
        old_protect: *mut u32,
    ) -> i32;
    fn FlushInstructionCache(
        process: *mut c_void,
        address: *const c_void,
        size: usize,
    ) -> i32;
}

const PAGE: usize = 0x1000;
const GRANULARITY: usize = 0x10000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatchError {
    /// The image does not hold the expected bytes or pointer.
    OtherCode,
    /// No page within a 32-bit jump of the call site.
    NoRoomNearby,
    /// A page or the site could not be made writable or executable.
    Protect,
    /// The instruction cache could not be flushed after writing.
    Flush,
    /// A write failed after copying and putting the original bytes back
    /// failed too; the site may still hold the new bytes.
    IncompleteRollback,
}

/// Whether `code` (at least 5 bytes at address `site`) is `call target`.
pub fn is_call_to(code: &[u8], site: usize, target: usize) -> bool {
    code.len() >= 5
        && code[0] == 0xE8
        && (site as i64 + 5 + i64::from(i32::from_le_bytes([code[1], code[2], code[3], code[4]])))
            as usize
            == target
}

/// Replaces the pointer at `at` with `new` if it is `expected`; changes
/// nothing otherwise.
///
/// # Safety
/// `at` is a mapped, pointer-sized slot of a mapped image, and no thread is
/// reading it while it is written.
pub unsafe fn replace_pointer(at: usize, expected: usize, new: usize) -> Result<(), PatchError> {
    let slot = at as *const usize;
    // SAFETY: the caller's mapped slot.
    if unsafe { slot.read_unaligned() } != expected {
        return Err(PatchError::OtherCode);
    }
    // SAFETY: the caller's promise; a pointer is written like any bytes.
    unsafe { write(at, &new.to_le_bytes(), PAGE_READWRITE, &expected.to_le_bytes()) }
}

/// Redirects the `call target` at `site` to a thunk that sets `edx` to
/// `value` and then continues in `target`. Refuses (and changes nothing)
/// unless the 5 bytes at `site` are that call.
///
/// # Safety
/// `site` is mapped title code that no thread runs yet.
pub unsafe fn redirect_call(
    site: usize,
    target: usize,
    value: u32,
) -> Result<(), PatchError> {
    // SAFETY: the caller's mapped code.
    let found = unsafe { slice::from_raw_parts(site as *const u8, 5) };
    if !is_call_to(found, site, target) {
        return Err(PatchError::OtherCode);
    }
    let thunk = alloc_near(site)?;
    let code = thunk_code(value, target);
    // SAFETY: our fresh private page, writable now and executable after.
    unsafe {
        ptr::copy_nonoverlapping(code.as_ptr(), thunk as *mut u8, code.len());
        let mut old = 0u32;
        if VirtualProtect(thunk as *const c_void, PAGE, PAGE_EXECUTE_READ, &mut old) == 0 {
            return Err(PatchError::Protect);
        }
        if FlushInstructionCache(GetCurrentProcess(), thunk as *const c_void, code.len()) == 0 {
            return Err(PatchError::Flush);
        }
    }
    let jump = i32::try_from(thunk as i64 - (site as i64 + 5))
        .map_err(|_| PatchError::NoRoomNearby)?;
    let mut call = [0xE8, 0, 0, 0, 0];
    call[1..].copy_from_slice(&jump.to_le_bytes());
    // Snapshot the checked call before overwriting it: `found` aliases the
    // site, so it cannot serve as the undo bytes.
    let mut undo = [0u8; 5];
    undo.copy_from_slice(found);
    // SAFETY: the caller's promise; the bytes were checked above.
    unsafe { write(site, &call, PAGE_EXECUTE_READWRITE, &undo) }
}

/// `mov edx, value ; jmp qword ptr [rip+0] ; target`.
fn thunk_code(value: u32, target: usize) -> [u8; 19] {
    let mut code = [0u8; 19];
    code[0] = 0xBA; // mov edx, imm32
    code[1..5].copy_from_slice(&value.to_le_bytes());
    code[5..11].copy_from_slice(&[0xFF, 0x25, 0, 0, 0, 0]); // jmp [rip+0]
    code[11..].copy_from_slice(&(target as u64).to_le_bytes());
    code
}

/// Writes `bytes` at `at` under `protect`, restoring the old protection
/// afterwards and checking both that and the instruction-cache flush.
/// If a step after the copy fails, `undo` (the bytes being replaced) is
/// put back before the error is returned, so an `Err` other than
/// `IncompleteRollback` means the range holds what it held before.
///
/// # Safety
/// `at..at + bytes.len()` is mapped memory the caller may write, and no
/// thread is using it for the duration of the write; `undo` has the same
/// length as `bytes` and does not alias `at`.
unsafe fn write(
    at: usize,
    bytes: &[u8],
    protect: u32,
    undo: &[u8],
) -> Result<(), PatchError> {
    match unsafe { write_checked(at, bytes, protect) } {
        Ok(()) => Ok(()),
        Err((error, false)) => Err(error),
        Err((error, true)) => match unsafe { write_checked(at, undo, protect) } {
            Ok(()) => Err(error),
            Err(_) => Err(PatchError::IncompleteRollback),
        },
    }
}

/// One checked protect-copy-restore-flush pass. The bool in the error
/// reports whether the copy already happened when the failure hit.
///
/// # Safety
/// `at..at + bytes.len()` is mapped memory the caller may write, and no
/// thread is using it for the duration of the write.
unsafe fn write_checked(
    at: usize,
    bytes: &[u8],
    protect: u32,
) -> Result<(), (PatchError, bool)> {
    let mut old = 0u32;
    // SAFETY: the caller's range.
    if unsafe { VirtualProtect(at as *const c_void, bytes.len(), protect, &mut old) } == 0 {
        return Err((PatchError::Protect, false));
    }
    // SAFETY: writable now, by the caller's promise.
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, bytes.len());
        let mut current = 0u32;
        if VirtualProtect(at as *const c_void, bytes.len(), old, &mut current) == 0 {
            return Err((PatchError::Protect, true));
        }
        if FlushInstructionCache(GetCurrentProcess(), at as *const c_void, bytes.len()) == 0 {
            return Err((PatchError::Flush, true));
        }
    }
    Ok(())
}

/// A zeroed, read/write page within a 32-bit jump of `target`.
fn alloc_near(target: usize) -> Result<usize, PatchError> {
    let around = target & !(GRANULARITY - 1);
    for step in 1..=0x7fff {
        let distance = step * GRANULARITY;
        for candidate in [around.checked_add(distance), around.checked_sub(distance)] {
            let Some(address) = candidate else { continue };
            // SAFETY: reserving free address space; failure returns null.
            let page = unsafe {
                VirtualAlloc(address as *mut c_void, PAGE, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE)
            };
            if !page.is_null() {
                return Ok(page as usize);
            }
        }
    }
    Err(PatchError::NoRoomNearby)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::transmute;

    /// A private executable page holding `code`.
    fn code_page(code: &[u8]) -> usize {
        // SAFETY: a private test allocation; nothing runs its bytes while they are copied.
        unsafe {
            let page = VirtualAlloc(
                ptr::null_mut(),
                PAGE,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            );
            assert!(!page.is_null());
            ptr::copy_nonoverlapping(code.as_ptr(), page as *mut u8, code.len());
            FlushInstructionCache(GetCurrentProcess(), page, code.len());
            page as usize
        }
    }

    #[test]
    fn the_call_redirect_sets_edx_and_continues_in_the_target() {
        // target: mov eax, edx ; ret  (returns its second argument)
        let target = code_page(&[0x89, 0xD0, 0xC3]);
        // site: call target ; ret
        let site = code_page(&[0x90; 6]);
        let rel = i32::try_from(target as i64 - (site as i64 + 5)).unwrap();
        let mut site_code = [0xE8, 0, 0, 0, 0, 0xC3];
        site_code[1..5].copy_from_slice(&rel.to_le_bytes());
        // SAFETY: the private test page, still writable and run by no thread.
        unsafe { ptr::copy_nonoverlapping(site_code.as_ptr(), site as *mut u8, site_code.len()) };
        // SAFETY: the page holds the call to the target, and no thread runs it.
        unsafe { redirect_call(site, target, 1) }.unwrap();
        // SAFETY: the page's code: call the (now redirected) site, returning edx.
        let call: unsafe extern "system" fn(u64, u64) -> u32 = unsafe { transmute(site) };
        // The second argument arrives in edx; the thunk overrides it.
        // SAFETY: a plain call of the test page's code.
        assert_eq!(unsafe { call(7, 0) }, 1);
    }

    #[test]
    fn refuses_a_site_that_is_not_the_expected_call() {
        let code = [0x90u8; 16];
        let site = code_page(&code);
        // SAFETY: the page is mapped code; deliberately wrong bytes must be refused.
        let error = unsafe { redirect_call(site, site + 0x1000, 1) }.unwrap_err();
        assert_eq!(error, PatchError::OtherCode);
        // SAFETY: inside the test page.
        assert_eq!(unsafe { slice::from_raw_parts(site as *const u8, 5) }, &code[..5]);
    }

    #[test]
    fn the_thunk_sets_edx_and_jumps_to_the_target() {
        let code = thunk_code(1, 0x1_4000_0000);
        assert_eq!(&code[..5], &[0xBA, 1, 0, 0, 0]);
        assert_eq!(&code[5..11], &[0xFF, 0x25, 0, 0, 0, 0]);
        assert_eq!(&code[11..], &0x1_4000_0000u64.to_le_bytes());
    }

    #[test]
    fn a_pointer_is_replaced_only_when_it_is_the_expected_one() {
        let mut slot = 0x1234usize;
        let at = &raw mut slot as usize;
        // SAFETY: an aligned local slot no other thread uses.
        unsafe { replace_pointer(at, 0x1234, 0x5678) }.unwrap();
        assert_eq!(slot, 0x5678);
        // SAFETY: as above; the slot no longer holds 0x1234.
        assert_eq!(unsafe { replace_pointer(at, 0x1234, 0x9abc) }, Err(PatchError::OtherCode));
        assert_eq!(slot, 0x5678);
    }
}
