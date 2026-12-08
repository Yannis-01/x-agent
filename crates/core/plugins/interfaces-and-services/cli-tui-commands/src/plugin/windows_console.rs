//! Notify only the terminal's process group, and recover the console for older clients.

use std::{
    io::{self, Write},
    os::windows::io::AsRawHandle,
};
use tokio::process::{Child, Command};
use windows_sys::Win32::System::{
    Console::{
        CTRL_BREAK_EVENT, ENABLE_LINE_INPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING,
        GenerateConsoleCtrlEvent, GetConsoleMode, SetConsoleMode,
    },
    Threading::CREATE_NEW_PROCESS_GROUP,
};

pub(super) struct Console {
    input: Option<u32>,
    output: Option<u32>,
}

fn mode(stream: &impl AsRawHandle) -> Option<u32> {
    let mut flags = 0;
    // The stream owns its handle throughout the call. Redirected streams have no console mode.
    (unsafe { GetConsoleMode(stream.as_raw_handle(), &mut flags) } != 0).then_some(flags)
}

pub(super) fn prepare(command: &mut Command) -> Console {
    command.creation_flags(CREATE_NEW_PROCESS_GROUP);
    Console {
        input: mode(&io::stdin()),
        output: mode(&io::stdout()),
    }
}

pub(super) fn request_stop(child: &Child) {
    if let Some(group) = child.id().filter(|id| *id != 0) {
        // The group ID is the PID of the child spawned with CREATE_NEW_PROCESS_GROUP.
        unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, group) };
    }
}

impl Console {
    pub(super) fn restore_after_interrupt(&self) {
        let input = io::stdin();
        let mut output = io::stdout();
        let current_input = mode(&input);
        let current_output = mode(&output);
        // A default Ctrl+Break handler or a forced exit skips the TUI's drop guard.
        // Only unwind its full-screen modes when we actually observed it enter raw input.
        if self.input.is_some_and(|m| m & ENABLE_LINE_INPUT != 0)
            && current_input.is_some_and(|m| m & ENABLE_LINE_INPUT == 0)
            && current_output.is_some_and(|m| m & ENABLE_VIRTUAL_TERMINAL_PROCESSING != 0)
        {
            let _ = output.write_all(b"\x1b[?25h\x1b[?1004l\x1b[?2004l\x1b[?1049l");
            let _ = output.flush();
        }
        if let Some(flags) = self.output.filter(|m| Some(*m) != current_output) {
            // Restore only the mode read from this same console handle before spawning.
            unsafe { SetConsoleMode(output.as_raw_handle(), flags) };
        }
        if let Some(flags) = self.input.filter(|m| Some(*m) != current_input) {
            unsafe { SetConsoleMode(input.as_raw_handle(), flags) };
        }
    }
}
