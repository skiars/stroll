use std::collections::VecDeque;

use alacritty_terminal::vte::{Params, Perform};

// Contour color palette update notifications.
const COLOR_SCHEME_NOTIFICATIONS: u16 = 2031;
pub(super) const UNSUPPORTED_MODE_REPORT: &str = "\x1b[?2031;0$y";

#[derive(Default)]
pub(super) struct AppearanceRequests {
    pub(super) notifications: bool,
    pub(super) scheme_requested: bool,
    // VTE can defer replies until the end of a synchronized update.
    pub(super) mode_reports: VecDeque<bool>,
}

impl Perform for AppearanceRequests {
    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: char) {
        if ignore {
            return;
        }
        match (intermediates, action) {
            ([b'?'], 'h' | 'l')
                if params
                    .iter()
                    .any(|param| param.first() == Some(&COLOR_SCHEME_NOTIFICATIONS)) =>
            {
                self.notifications = action == 'h';
            }
            ([b'?', b'$'], 'p')
                if params.iter().next().and_then(|param| param.first())
                    == Some(&COLOR_SCHEME_NOTIFICATIONS) =>
            {
                self.mode_reports.push_back(self.notifications);
            }
            ([b'?'], 'n') if params.len() == 1 && params.iter().next() == Some(&[996]) => {
                self.scheme_requested = true;
            }
            _ => {}
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], ignore: bool, byte: u8) {
        if !ignore && intermediates.is_empty() && byte == b'c' {
            self.notifications = false;
        }
    }

    fn terminated(&self) -> bool {
        self.scheme_requested
    }
}
