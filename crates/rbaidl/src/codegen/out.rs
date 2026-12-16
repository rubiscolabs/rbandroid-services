//! A tiny indenting writer.

#[derive(Default)]
pub struct Out {
    pub buf: String,
    indent: usize,
}

impl Out {
    pub fn new() -> Out {
        Out::default()
    }
    pub fn line(&mut self, s: &str) {
        if s.is_empty() {
            self.buf.push('\n');
            return;
        }
        for _ in 0..self.indent {
            self.buf.push_str("    ");
        }
        self.buf.push_str(s);
        self.buf.push('\n');
    }
    /// A line that opens a block (`... {`): indents what follows.
    pub fn open(&mut self, s: &str) {
        self.line(s);
        self.indent += 1;
    }
    /// Closes a block: dedents, then writes `s` (usually `}`).
    pub fn close(&mut self, s: &str) {
        self.indent = self.indent.saturating_sub(1);
        self.line(s);
    }
    pub fn blank(&mut self) {
        if !self.buf.ends_with("\n\n") && !self.buf.is_empty() {
            self.buf.push('\n');
        }
    }
    /// Appends already-formatted lines (each one is indented).
    pub fn lines(&mut self, s: &str) {
        for l in s.lines() {
            self.line(l);
        }
    }
}
