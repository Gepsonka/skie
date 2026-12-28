//! Helpers for spawning the programs Skie drives (`podman`, `kubectl`, `docker-compose`, `ssh`...).

use std::process::Command;

/// Keeps a spawned console program from opening its own console window.
///
/// Release builds on Windows use the GUI subsystem, so Skie has no console of its own and every
/// child process that is a console program would otherwise flash a new window. A no-op elsewhere.
#[cfg_attr(
    not(windows),
    expect(
        clippy::missing_const_for_fn,
        reason = "const only off Windows; the Windows body calls CommandExt::creation_flags"
    )
)]
pub fn no_console(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Lets any other program put its window in front.
///
/// Windows otherwise allows that only to the program the user is working with. Skie calls it right
/// before asking the Skie that is already running for its window. A no-op elsewhere.
#[cfg_attr(
    not(windows),
    expect(
        clippy::missing_const_for_fn,
        reason = "const only off Windows; the Windows body calls into the system"
    )
)]
#[cfg_attr(
    windows,
    expect(unsafe_code, reason = "a Win32 call without a safe wrapper in std")
)]
pub fn let_others_take_focus() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
        // SAFETY: takes a plain number. Failing only means the window may open behind others.
        unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    }
}
