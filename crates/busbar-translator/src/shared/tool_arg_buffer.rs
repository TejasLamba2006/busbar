//! Amortized-linear buffering for streamed tool arguments.

use std::collections::HashMap;
use std::collections::hash_map::Entry;

#[derive(Debug, Default)]
pub struct ToolArgBuffer(HashMap<usize, String>);
impl ToolArgBuffer {
    /// Appends argument fragment to call index.
    pub fn push(&mut self, index: usize, fragment: &str) {
        match self.0.entry(index) {
            Entry::Occupied(mut entry) => {
                entry.get_mut().push_str(fragment);
            }
            Entry::Vacant(entry) => {
                entry.insert(fragment.to_owned());
            }
        }
    }
    /// Borrows accumulated argument bytes without copying.
    pub fn get(&self, index: usize) -> &str {
        self.0.get(&index).map_or("", String::as_str)
    }
    /// Removes and returns accumulated arguments.
    pub fn take(&mut self, index: usize) -> Option<String> {
        self.0.remove(&index)
    }
    /// Clears all stream fragments.
    pub fn clear(&mut self) {
        self.0.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn indexes_accumulate_independently_and_take_clears() {
        let mut buffer = ToolArgBuffer::default();
        buffer.push(2, "{\"x\":");
        buffer.push(1, "[]");
        buffer.push(2, "1}");
        assert_eq!(buffer.get(2), "{\"x\":1}");
        assert_eq!(buffer.take(2).as_deref(), Some("{\"x\":1}"));
        assert_eq!(buffer.get(2), "");
        assert_eq!(buffer.get(1), "[]");
    }
}
