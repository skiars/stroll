/// Original bytes represented by one U+FFFD in a UTF-8 editor buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct InvalidUtf8 {
    offset: usize,
    bytes: [u8; 3],
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct InvalidUtf8Change {
    pub before: Vec<InvalidUtf8>,
    pub after: Vec<InvalidUtf8>,
}

impl InvalidUtf8 {
    pub fn new(offset: usize, bytes: &[u8]) -> Self {
        // An invalid UTF-8 sequence consumes at most three non-ASCII bytes.
        let mut packed = [0; 3];
        packed[..bytes.len()].copy_from_slice(bytes);
        Self {
            offset,
            bytes: packed,
        }
    }

    pub fn offset(self) -> usize {
        self.offset
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes[..self.bytes.iter().position(|&byte| byte == 0).unwrap_or(3)]
    }

    pub(super) fn at(mut self, offset: usize) -> Self {
        self.offset = offset;
        self
    }
}
