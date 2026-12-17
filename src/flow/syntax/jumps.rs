//! Where `break`, `continue`, `return` and exceptions go in the Python and JavaScript graphs: the
//! constructs around a statement, innermost last, and the `finally` (or `with` exit) code a jump
//! runs on its way out. A `finally` is walked once per way out that crosses it (normal end,
//! `return`, `break`, an exception, ...), so each copy leads only where its jump goes.

use tree_sitter::Node;

use super::{EXIT, Graph, node_lines};

/// A transfer of control out of a statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Jump {
    Break(Option<String>),
    Continue(Option<String>),
    Return,
    Raise,
}

impl Jump {
    /// The edge label for the jump.
    pub(super) fn word(&self) -> &'static str {
        match self {
            Jump::Break(_) => "break",
            Jump::Continue(_) => "continue",
            Jump::Return => "return",
            Jump::Raise => "raise",
        }
    }

    /// `break`, `break outer`, `return`, ...: what a cleanup copy for this jump is named after.
    fn name(&self) -> String {
        match self {
            Jump::Break(Some(label)) | Jump::Continue(Some(label)) => {
                format!("{} {label}", self.word())
            }
            Jump::Raise => "exception".to_string(),
            _ => self.word().to_string(),
        }
    }
}

/// A construct around the current statement.
pub(super) enum Frame<'t> {
    Loop {
        labels: Vec<String>,
        brk: usize,
        cont: usize,
    },
    /// A JavaScript `switch`: `break` leaves it, `continue` goes on to the loop around it.
    Switch { brk: usize },
    /// A labelled JavaScript statement that is no loop: only `break label` leaves it.
    Labeled { labels: Vec<String>, brk: usize },
    /// A `try` body: exceptions go to `dispatch` (the `except` test or the `catch` block).
    Handler { dispatch: usize },
    /// Code every way out runs, with the copies made so far by the jump they serve.
    Cleanup {
        code: Cleanup<'t>,
        copies: Vec<(Jump, usize)>,
    },
}

/// What a [`Frame::Cleanup`] runs.
#[derive(Clone)]
pub(super) enum Cleanup<'t> {
    /// A `finally` clause.
    Finally(Node<'t>),
    /// A Python `with` statement's `__exit__`, on the statement's first line.
    Exit { label: String, line: u32 },
}

enum Target {
    Block(usize),
    /// Through the cleanup frame at this index first.
    Cleanup(usize),
    Exit,
    Nowhere,
}

/// Where `jump` goes from inside `frames`.
fn target(frames: &[Frame], jump: &Jump) -> Target {
    for (at, frame) in frames.iter().enumerate().rev() {
        let found = match (frame, jump) {
            (Frame::Cleanup { .. }, _) => return Target::Cleanup(at),
            (Frame::Handler { dispatch }, Jump::Raise) => Some(*dispatch),
            (Frame::Loop { brk, .. } | Frame::Switch { brk }, Jump::Break(None)) => Some(*brk),
            (
                Frame::Loop { labels, brk, .. } | Frame::Labeled { labels, brk },
                Jump::Break(Some(name)),
            ) => labels.contains(name).then_some(*brk),
            (Frame::Loop { cont, .. }, Jump::Continue(None)) => Some(*cont),
            (Frame::Loop { labels, cont, .. }, Jump::Continue(Some(name))) => {
                labels.contains(name).then_some(*cont)
            }
            _ => None,
        };
        if let Some(block) = found {
            return Target::Block(block);
        }
    }
    match jump {
        Jump::Return | Jump::Raise => Target::Exit,
        Jump::Break(_) | Jump::Continue(_) => Target::Nowhere,
    }
}

/// The walking a language's walker shares: jumps through the frames, cleanup copies, and plain
/// statements that may raise.
pub(super) trait Walk<'t> {
    fn graph(&mut self) -> &mut Graph;
    fn frames(&mut self) -> &mut Vec<Frame<'t>>;
    /// A `finally` clause's statements from `cur`.
    fn finally_body(&mut self, clause: Node<'t>, cur: usize) -> Option<usize>;

    /// An edge `label` from `from` to where `jump` goes, through any cleanup on the way.
    fn jump(&mut self, from: usize, jump: Jump, label: &str) {
        let to = match target(self.frames(), &jump) {
            Target::Block(block) => block,
            Target::Exit => EXIT,
            Target::Nowhere => return,
            Target::Cleanup(at) => crate::ensure_sufficient_stack(|| self.cleanup_copy(at, jump)),
        };
        self.graph().link(from, to, label);
    }

    /// Whether an exception here reaches a handler or a cleanup (else it leaves the function, and
    /// a statement that may raise needs no edge of its own).
    fn protected(&mut self) -> bool {
        !matches!(target(self.frames(), &Jump::Raise), Target::Exit)
    }

    /// The cleanup at `frames[at]` walked for `jump`, which then goes on outward; made once per
    /// jump. Returns the copy's first block.
    fn cleanup_copy(&mut self, at: usize, jump: Jump) -> usize {
        let Frame::Cleanup { code, copies } = &self.frames()[at] else {
            unreachable!("a cleanup target is a cleanup frame");
        };
        if let Some((_, entry)) = copies.iter().find(|(made, _)| *made == jump) {
            return *entry;
        }
        let code = code.clone();
        // The copy runs outside the construct: only the frames around it apply.
        let inner = self.frames().split_off(at);
        let (entry, end) = self.run_cleanup(code, &format!(" ({})", jump.name()));
        if let Some(end) = end {
            let word = jump.word();
            self.jump(end, jump.clone(), word);
        }
        self.frames().extend(inner);
        if let Frame::Cleanup { copies, .. } = &mut self.frames()[at] {
            copies.push((jump, entry));
        }
        entry
    }

    /// One copy of `code`, its blocks named with `suffix`: its first block and its end.
    fn run_cleanup(&mut self, code: Cleanup<'t>, suffix: &str) -> (usize, Option<usize>) {
        match code {
            Cleanup::Finally(clause) => {
                let entry = self.graph().block("goto", &format!("finally{suffix}"));
                let line = node_lines(clause).0;
                self.graph().cover_lines(entry, line, line);
                let body = self.graph().block("goto", "");
                self.graph().link(entry, body, "");
                (entry, self.finally_body(clause, body))
            }
            Cleanup::Exit { label, line } => {
                let entry = self.graph().block("goto", &format!("{label}{suffix}"));
                self.graph().cover_lines(entry, line, line);
                (entry, Some(entry))
            }
        }
    }

    /// Pops the innermost frame, a cleanup, and runs one copy of it after `ends` (the paths that
    /// finish the construct normally): the copy's end.
    fn close_cleanup(&mut self, ends: Vec<usize>) -> Option<usize> {
        let Some(Frame::Cleanup { code, .. }) = self.frames().pop() else {
            unreachable!("a construct's cleanup frame is the innermost at its end");
        };
        if ends.is_empty() {
            return None;
        }
        let (entry, end) = self.run_cleanup(code, "");
        for at in ends {
            self.graph().link(at, entry, "");
        }
        end
    }

    /// `cur`, or a new block after it when `cur` already holds code: where a statement that
    /// splits a block goes.
    fn fresh(&mut self, cur: usize) -> usize {
        let graph = self.graph();
        let block = &graph.blocks[cur];
        if block.lines.is_none() && block.kind == "goto" {
            return cur;
        }
        let next = graph.block("goto", "");
        graph.link(cur, next, "");
        next
    }

    /// The block for a statement that may raise (`raises`): where a handler or a cleanup would
    /// see the exception, a block of its own with an `exception` edge, so the handler sees every
    /// definition made before it; else `cur`. Also whether it got that edge.
    fn own(&mut self, node: Node<'t>, cur: usize, raises: bool) -> (usize, bool) {
        if !(raises && self.protected()) {
            self.graph().cover(cur, node);
            return (cur, false);
        }
        let at = self.fresh(cur);
        self.graph().cover(at, node);
        self.jump(at, Jump::Raise, "exception");
        (at, true)
    }

    /// A statement with no control flow of its own; after one that got an `exception` edge, the
    /// code goes on in a new block.
    fn plain(&mut self, node: Node<'t>, cur: usize, raises: bool) -> usize {
        let (at, split) = self.own(node, cur, raises);
        if !split {
            return at;
        }
        let next = self.graph().block("goto", "");
        self.graph().link(at, next, "");
        next
    }

    /// An `exception` edge out of `block` (a test, a loop header) when what it evaluates may
    /// raise inside a handler or a cleanup.
    fn may_raise_at(&mut self, block: usize, raises: bool) {
        if raises && self.protected() {
            self.jump(block, Jump::Raise, "exception");
        }
    }
}
