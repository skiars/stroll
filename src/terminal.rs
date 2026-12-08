mod emulator;

pub(crate) use crate::pty::{Command, Event, ExitStatus, Process, PtySize, Title, shell};
pub(crate) use emulator::{
    Cell, Emulator, Frame, Link, LinkTarget, MouseAction, Rgb, SearchMatches, SelectionAction,
    bounded_scrollback,
};
