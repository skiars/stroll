mod emulator;

pub(crate) use crate::pty::{Command, Event, Process, PtySize, Title, shell};
pub(crate) use emulator::{
    Cell, Emulator, Frame, Link, LinkTarget, MouseAction, Rgb, SelectionAction, bounded_scrollback,
};
