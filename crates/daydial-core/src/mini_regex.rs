//! Pure-Rust, zero-dependency, linear-time Thompson NFA regular expression engine
//! for DayDial rule matching (`re:...`).
//!
//! Security & performance guarantees:
//! - Strictly linear worst-case time `O(|states| * |input|)` via Thompson NFA lockstep
//!   simulation with iterative epsilon-closure (immune to catastrophic backtracking / ReDoS).
//! - Hard compile-time caps on pattern byte length (`MAX_PATTERN_BYTES = 256`),
//!   compiled NFA instruction count (`MAX_STATES = 512`), bounded quantifier repetitions
//!   (`MAX_REPEAT_BOUND = 64`), and group nesting depth (`MAX_GROUP_DEPTH = 16`).
//! - Hard match-time scan cap (`MAX_INPUT_CHARS = 4096`) to bound pathological inputs.
//! - Zero external crates, zero panics on untrusted patterns.

use std::fmt;

pub const MAX_PATTERN_BYTES: usize = 256;
pub const MAX_STATES: usize = 512;
pub const MAX_REPEAT_BOUND: usize = 64;
pub const MAX_GROUP_DEPTH: usize = 16;
pub const MAX_INPUT_CHARS: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegexError {
    EmptyPattern,
    PatternTooLong { len: usize, max: usize },
    TooComplex { max_states: usize },
    NestingTooDeep { max_depth: usize },
    InvalidSyntax(String),
}

impl fmt::Display for RegexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyPattern => write!(f, "正则表达式不能为空"),
            Self::PatternTooLong { len, max } => {
                write!(f, "正则表达式过长（{len} 字节，上限 {max} 字节）")
            }
            Self::TooComplex { max_states } => {
                write!(f, "正则表达式过于复杂（超过 {max_states} 状态上限）")
            }
            Self::NestingTooDeep { max_depth } => {
                write!(f, "正则表达式括号嵌套过深（上限 {max_depth} 层）")
            }
            Self::InvalidSyntax(msg) => write!(f, "正则语法错误: {msg}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CharMatcher {
    Any,
    Literal(char),
    Digit { negated: bool },
    Word { negated: bool },
    Space { negated: bool },
    Class { negated: bool, items: Vec<ClassItem> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ClassItem {
    Single(char),
    Range(char, char),
    Digit { negated: bool },
    Word { negated: bool },
    Space { negated: bool },
}

impl CharMatcher {
    #[inline]
    fn matches(&self, ch: char, case_insensitive: bool) -> bool {
        let c = if case_insensitive { fold_char(ch) } else { ch };
        match self {
            Self::Any => true,
            Self::Literal(lit) => c == *lit,
            Self::Digit { negated } => ch.is_ascii_digit() ^ *negated,
            Self::Word { negated } => is_word_char(ch) ^ *negated,
            Self::Space { negated } => ch.is_whitespace() ^ *negated,
            Self::Class { negated, items } => {
                let mut hit = false;
                for item in items {
                    let matched = match item {
                        ClassItem::Single(s) => c == *s,
                        ClassItem::Range(lo, hi) => {
                            range_matches(*lo, *hi, ch, case_insensitive)
                        }
                        ClassItem::Digit { negated: n } => ch.is_ascii_digit() ^ *n,
                        ClassItem::Word { negated: n } => is_word_char(ch) ^ *n,
                        ClassItem::Space { negated: n } => ch.is_whitespace() ^ *n,
                    };
                    if matched {
                        hit = true;
                        break;
                    }
                }
                hit ^ *negated
            }
        }
    }
}

#[inline]
fn fold_char(c: char) -> char {
    if c.is_ascii() {
        c.to_ascii_lowercase()
    } else {
        c.to_lowercase().next().unwrap_or(c)
    }
}

#[inline]
fn range_matches(lo: char, hi: char, ch: char, case_insensitive: bool) -> bool {
    if ch >= lo && ch <= hi {
        return true;
    }
    if !case_insensitive {
        return false;
    }
    let folded = fold_char(ch);
    if folded >= lo && folded <= hi {
        return true;
    }
    let upper = if ch.is_ascii() {
        ch.to_ascii_uppercase()
    } else {
        ch.to_uppercase().next().unwrap_or(ch)
    };
    upper >= lo && upper <= hi && fold_char(upper) == folded
}

#[inline]
fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Assertion {
    Start,
    End,
    WordBoundary,
    NotWordBoundary,
}

#[derive(Debug, Clone)]
enum Inst {
    Match,
    Char(CharMatcher, usize),
    Assert(Assertion, usize),
    Jump(usize),
    Split(usize, usize),
}

/// Compiled linear-time Thompson NFA regex.
#[derive(Debug, Clone)]
pub struct MiniRegex {
    case_insensitive: bool,
    anchored_start: bool,
    insts: Vec<Inst>,
    start: usize,
}

impl MiniRegex {
    /// Compile a regex pattern. Defaults to case-insensitive matching; prepend `(?-i)`
    /// to opt into case-sensitive matching, or `(?i)` for explicit case-insensitive.
    pub fn compile(raw: &str) -> Result<Self, RegexError> {
        if raw.len() > MAX_PATTERN_BYTES {
            return Err(RegexError::PatternTooLong {
                len: raw.len(),
                max: MAX_PATTERN_BYTES,
            });
        }
        let mut case_insensitive = true;
        let mut body = raw;
        loop {
            if let Some(rest) = body.strip_prefix("(?i)") {
                case_insensitive = true;
                body = rest;
            } else if let Some(rest) = body.strip_prefix("(?-i)") {
                case_insensitive = false;
                body = rest;
            } else {
                break;
            }
        }
        if body.is_empty() {
            return Err(RegexError::EmptyPattern);
        }

        let chars: Vec<char> = body.chars().collect();
        let mut parser = Parser {
            chars: &chars,
            pos: 0,
            depth: 0,
            case_insensitive,
        };
        let ast = parser.parse_alt()?;
        if parser.pos < parser.chars.len() {
            return Err(RegexError::InvalidSyntax(format!(
                "意外字符 '{}'",
                parser.chars[parser.pos]
            )));
        }

        let anchored_start = ast_always_starts_with_caret(&ast);
        let mut compiler = Compiler {
            insts: Vec::with_capacity(32),
        };
        let frag = compiler.emit(&ast)?;
        let match_pc = compiler.push(Inst::Match)?;
        compiler.patch(frag.outs, match_pc);

        Ok(Self {
            case_insensitive,
            anchored_start,
            insts: compiler.insts,
            start: frag.start,
        })
    }

    /// Returns `true` if the regex matches anywhere inside `text` (respecting `^`/`$`/`\b`).
    pub fn is_match(&self, text: &str) -> bool {
        let mut iter = text.chars();
        let chars: Vec<char> = iter.by_ref().take(MAX_INPUT_CHARS).collect();
        let truncated_next = iter.next();
        let n_states = self.insts.len();
        if n_states == 0 {
            return false;
        }

        let mut curr: Vec<usize> = Vec::with_capacity(32);
        let mut next: Vec<usize> = Vec::with_capacity(32);
        let mut work: Vec<usize> = Vec::with_capacity(32);
        let mut visited: Vec<u32> = vec![0; n_states];
        let mut gen: u32 = 1;

        // Seed initial state at position 0
        let prev0: Option<char> = None;
        let next0: Option<char> = chars.first().copied();
        if self.add_epsilon(
            self.start,
            prev0,
            next0,
            &mut curr,
            &mut work,
            &mut visited,
            gen,
        ) {
            return true;
        }

        for (i, &ch) in chars.iter().enumerate() {
            next.clear();
            gen = gen.wrapping_add(1);
            if gen == 0 {
                visited.fill(0);
                gen = 1;
            }
            let after_ch = chars.get(i + 1).copied().or(truncated_next);

            // Unanchored search: allow a fresh match to begin at every character position
            if !self.anchored_start {
                if self.add_epsilon(
                    self.start,
                    Some(ch),
                    after_ch,
                    &mut next,
                    &mut work,
                    &mut visited,
                    gen,
                ) {
                    return true;
                }
            }

            for &pc in &curr {
                if let Inst::Char(ref matcher, target) = self.insts[pc] {
                    if matcher.matches(ch, self.case_insensitive)
                        && self.add_epsilon(
                            target,
                            Some(ch),
                            after_ch,
                            &mut next,
                            &mut work,
                            &mut visited,
                            gen,
                        )
                    {
                        return true;
                    }
                }
            }

            std::mem::swap(&mut curr, &mut next);
            if curr.is_empty() && self.anchored_start {
                return false;
            }
        }

        false
    }

    #[allow(clippy::too_many_arguments)]
    fn add_epsilon(
        &self,
        start_pc: usize,
        prev_ch: Option<char>,
        next_ch: Option<char>,
        out: &mut Vec<usize>,
        work: &mut Vec<usize>,
        visited: &mut [u32],
        gen: u32,
    ) -> bool {
        work.clear();
        work.push(start_pc);
        while let Some(pc) = work.pop() {
            if visited[pc] == gen {
                continue;
            }
            visited[pc] = gen;
            match self.insts[pc] {
                Inst::Match => return true,
                Inst::Char(_, _) => out.push(pc),
                Inst::Jump(t) => work.push(t),
                Inst::Split(a, b) => {
                    work.push(b);
                    work.push(a);
                }
                Inst::Assert(a, t) => {
                    let ok = match a {
                        Assertion::Start => prev_ch.is_none(),
                        Assertion::End => next_ch.is_none(),
                        Assertion::WordBoundary => {
                            let p = prev_ch.is_some_and(is_word_char);
                            let n = next_ch.is_some_and(is_word_char);
                            p != n
                        }
                        Assertion::NotWordBoundary => {
                            let p = prev_ch.is_some_and(is_word_char);
                            let n = next_ch.is_some_and(is_word_char);
                            p == n
                        }
                    };
                    if ok {
                        work.push(t);
                    }
                }
            }
        }
        false
    }
}

// ============================================================================
// AST + Recursive-Descent Parser (bounded nesting depth)
// ============================================================================

#[derive(Debug, Clone)]
enum Ast {
    Empty,
    Char(CharMatcher),
    Assert(Assertion),
    Concat(Vec<Ast>),
    Alt(Vec<Ast>),
    Repeat {
        inner: Box<Ast>,
        min: usize,
        max: Option<usize>,
    },
}

fn ast_always_starts_with_caret(ast: &Ast) -> bool {
    match ast {
        Ast::Assert(Assertion::Start) => true,
        Ast::Concat(items) => items.first().is_some_and(ast_always_starts_with_caret),
        Ast::Alt(branches) => !branches.is_empty() && branches.iter().all(ast_always_starts_with_caret),
        _ => false,
    }
}

struct Parser<'a> {
    chars: &'a [char],
    pos: usize,
    depth: usize,
    case_insensitive: bool,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += 1;
        Some(c)
    }

    fn parse_alt(&mut self) -> Result<Ast, RegexError> {
        let mut branches = vec![self.parse_concat()?];
        while self.peek() == Some('|') {
            self.bump();
            branches.push(self.parse_concat()?);
        }
        if branches.len() == 1 {
            Ok(branches.pop().unwrap_or(Ast::Empty))
        } else {
            Ok(Ast::Alt(branches))
        }
    }

    fn parse_concat(&mut self) -> Result<Ast, RegexError> {
        let mut items = Vec::new();
        while let Some(c) = self.peek() {
            if c == ')' || c == '|' {
                break;
            }
            items.push(self.parse_quantified()?);
        }
        match items.len() {
            0 => Ok(Ast::Empty),
            1 => Ok(items.pop().unwrap_or(Ast::Empty)),
            _ => Ok(Ast::Concat(items)),
        }
    }

    fn parse_quantified(&mut self) -> Result<Ast, RegexError> {
        let atom = self.parse_atom()?;
        match self.peek() {
            Some('*') => {
                self.bump();
                if self.peek() == Some('?') {
                    self.bump();
                }
                Ok(Ast::Repeat {
                    inner: Box::new(atom),
                    min: 0,
                    max: None,
                })
            }
            Some('+') => {
                self.bump();
                if self.peek() == Some('?') {
                    self.bump();
                }
                Ok(Ast::Repeat {
                    inner: Box::new(atom),
                    min: 1,
                    max: None,
                })
            }
            Some('?') => {
                self.bump();
                if self.peek() == Some('?') {
                    self.bump();
                }
                Ok(Ast::Repeat {
                    inner: Box::new(atom),
                    min: 0,
                    max: Some(1),
                })
            }
            Some('{') => {
                let saved = self.pos;
                if let Some((min, max)) = self.try_parse_braced_quantifier()? {
                    if self.peek() == Some('?') {
                        self.bump();
                    }
                    Ok(Ast::Repeat {
                        inner: Box::new(atom),
                        min,
                        max,
                    })
                } else {
                    self.pos = saved;
                    Ok(atom)
                }
            }
            _ => Ok(atom),
        }
    }

    fn try_parse_braced_quantifier(&mut self) -> Result<Option<(usize, Option<usize>)>, RegexError> {
        if self.bump() != Some('{') {
            return Ok(None);
        }
        let Some(min) = self.parse_digits() else {
            return Ok(None);
        };
        let max = match self.peek() {
            Some('}') => {
                self.bump();
                Some(min)
            }
            Some(',') => {
                self.bump();
                if self.peek() == Some('}') {
                    self.bump();
                    None
                } else if let Some(hi) = self.parse_digits() {
                    if self.bump() != Some('}') {
                        return Ok(None);
                    }
                    if hi < min {
                        return Err(RegexError::InvalidSyntax(
                            "量词上限不能小于下限".to_string(),
                        ));
                    }
                    Some(hi)
                } else {
                    return Ok(None);
                }
            }
            _ => return Ok(None),
        };
        if min > MAX_REPEAT_BOUND || max.is_some_and(|m| m > MAX_REPEAT_BOUND) {
            return Err(RegexError::InvalidSyntax(format!(
                "量词重复次数超过上限 {MAX_REPEAT_BOUND}"
            )));
        }
        Ok(Some((min, max)))
    }

    fn parse_digits(&mut self) -> Option<usize> {
        let start = self.pos;
        let mut val: usize = 0;
        while let Some(c) = self.peek() {
            if let Some(d) = c.to_digit(10) {
                self.bump();
                val = val.saturating_mul(10).saturating_add(d as usize);
            } else {
                break;
            }
        }
        if self.pos == start {
            None
        } else {
            Some(val)
        }
    }

    fn parse_atom(&mut self) -> Result<Ast, RegexError> {
        let Some(c) = self.bump() else {
            return Err(RegexError::InvalidSyntax("表达式意外结束".to_string()));
        };
        match c {
            '.' => Ok(Ast::Char(CharMatcher::Any)),
            '^' => Ok(Ast::Assert(Assertion::Start)),
            '$' => Ok(Ast::Assert(Assertion::End)),
            '*' | '+' | '?' => Err(RegexError::InvalidSyntax(format!(
                "量词 '{c}' 缺少作用对象"
            ))),
            '(' => {
                if self.depth >= MAX_GROUP_DEPTH {
                    return Err(RegexError::NestingTooDeep {
                        max_depth: MAX_GROUP_DEPTH,
                    });
                }
                self.depth += 1;
                // Accept non-capturing group `(?:...)`
                if self.peek() == Some('?') {
                    self.bump();
                    if self.bump() != Some(':') {
                        return Err(RegexError::InvalidSyntax(
                            "仅支持普通分组 (...) 与非捕获分组 (?:...)".to_string(),
                        ));
                    }
                }
                let inner = self.parse_alt()?;
                if self.bump() != Some(')') {
                    return Err(RegexError::InvalidSyntax("缺少右括号 ')'".to_string()));
                }
                self.depth -= 1;
                Ok(inner)
            }
            '[' => self.parse_class(),
            '\\' => self.parse_escape(),
            lit => {
                let ch = if self.case_insensitive {
                    fold_char(lit)
                } else {
                    lit
                };
                Ok(Ast::Char(CharMatcher::Literal(ch)))
            }
        }
    }

    fn parse_escape(&mut self) -> Result<Ast, RegexError> {
        let Some(c) = self.bump() else {
            return Err(RegexError::InvalidSyntax("末尾存在悬空转义符 '\\'".to_string()));
        };
        match c {
            'd' => Ok(Ast::Char(CharMatcher::Digit { negated: false })),
            'D' => Ok(Ast::Char(CharMatcher::Digit { negated: true })),
            'w' => Ok(Ast::Char(CharMatcher::Word { negated: false })),
            'W' => Ok(Ast::Char(CharMatcher::Word { negated: true })),
            's' => Ok(Ast::Char(CharMatcher::Space { negated: false })),
            'S' => Ok(Ast::Char(CharMatcher::Space { negated: true })),
            'b' => Ok(Ast::Assert(Assertion::WordBoundary)),
            'B' => Ok(Ast::Assert(Assertion::NotWordBoundary)),
            't' => Ok(Ast::Char(CharMatcher::Literal('\t'))),
            'n' => Ok(Ast::Char(CharMatcher::Literal('\n'))),
            'r' => Ok(Ast::Char(CharMatcher::Literal('\r'))),
            other => {
                let ch = if self.case_insensitive {
                    fold_char(other)
                } else {
                    other
                };
                Ok(Ast::Char(CharMatcher::Literal(ch)))
            }
        }
    }

    fn parse_class(&mut self) -> Result<Ast, RegexError> {
        let negated = if self.peek() == Some('^') {
            self.bump();
            true
        } else {
            false
        };
        let mut items = Vec::new();
        let mut first = true;
        while let Some(c) = self.peek() {
            if c == ']' && !first {
                self.bump();
                if items.is_empty() {
                    return Err(RegexError::InvalidSyntax("字符类 [] 不能为空".to_string()));
                }
                return Ok(Ast::Char(CharMatcher::Class { negated, items }));
            }
            first = false;
            let item = self.parse_class_item()?;
            if let ClassItem::Single(lo) = item {
                if self.peek() == Some('-') && self.chars.get(self.pos + 1).copied() != Some(']') {
                    self.bump(); // consume '-'
                    let hi_item = self.parse_class_item()?;
                    if let ClassItem::Single(hi) = hi_item {
                        if hi < lo {
                            return Err(RegexError::InvalidSyntax(
                                "字符类范围起点大于终点".to_string(),
                            ));
                        }
                        items.push(ClassItem::Range(lo, hi));
                        continue;
                    } else {
                        items.push(self.finalize_class_item(ClassItem::Single(lo)));
                        items.push(ClassItem::Single('-'));
                        items.push(self.finalize_class_item(hi_item));
                        continue;
                    }
                }
            }
            items.push(self.finalize_class_item(item));
        }
        Err(RegexError::InvalidSyntax("字符类缺少闭合 ']'".to_string()))
    }

    fn finalize_class_item(&self, item: ClassItem) -> ClassItem {
        match item {
            ClassItem::Single(c) if self.case_insensitive => ClassItem::Single(fold_char(c)),
            other => other,
        }
    }

    fn parse_class_item(&mut self) -> Result<ClassItem, RegexError> {
        let Some(c) = self.bump() else {
            return Err(RegexError::InvalidSyntax("字符类意外结束".to_string()));
        };
        if c == '\\' {
            let Some(esc) = self.bump() else {
                return Err(RegexError::InvalidSyntax("字符类中转义符不完整".to_string()));
            };
            return Ok(match esc {
                'd' => ClassItem::Digit { negated: false },
                'D' => ClassItem::Digit { negated: true },
                'w' => ClassItem::Word { negated: false },
                'W' => ClassItem::Word { negated: true },
                's' => ClassItem::Space { negated: false },
                'S' => ClassItem::Space { negated: true },
                't' => ClassItem::Single('\t'),
                'n' => ClassItem::Single('\n'),
                'r' => ClassItem::Single('\r'),
                other => ClassItem::Single(other),
            });
        }
        Ok(ClassItem::Single(c))
    }
}

// ============================================================================
// Thompson NFA Compiler (hard cap at MAX_STATES)
// ============================================================================

#[derive(Debug, Clone, Copy)]
enum OutSlot {
    Char(usize),
    Assert(usize),
    Jump(usize),
    SplitB(usize),
}

struct Frag {
    start: usize,
    outs: Vec<OutSlot>,
}

struct Compiler {
    insts: Vec<Inst>,
}

impl Compiler {
    fn push(&mut self, inst: Inst) -> Result<usize, RegexError> {
        if self.insts.len() >= MAX_STATES {
            return Err(RegexError::TooComplex {
                max_states: MAX_STATES,
            });
        }
        let pc = self.insts.len();
        self.insts.push(inst);
        Ok(pc)
    }

    fn patch(&mut self, outs: Vec<OutSlot>, target: usize) {
        for slot in outs {
            match slot {
                OutSlot::Char(pc) => {
                    if let Inst::Char(_, ref mut t) = self.insts[pc] {
                        *t = target;
                    }
                }
                OutSlot::Assert(pc) => {
                    if let Inst::Assert(_, ref mut t) = self.insts[pc] {
                        *t = target;
                    }
                }
                OutSlot::Jump(pc) => {
                    if let Inst::Jump(ref mut t) = self.insts[pc] {
                        *t = target;
                    }
                }
                OutSlot::SplitB(pc) => {
                    if let Inst::Split(_, ref mut b) = self.insts[pc] {
                        *b = target;
                    }
                }
            }
        }
    }

    fn emit(&mut self, ast: &Ast) -> Result<Frag, RegexError> {
        match ast {
            Ast::Empty => {
                let pc = self.push(Inst::Jump(0))?;
                Ok(Frag {
                    start: pc,
                    outs: vec![OutSlot::Jump(pc)],
                })
            }
            Ast::Char(matcher) => {
                let pc = self.push(Inst::Char(matcher.clone(), 0))?;
                Ok(Frag {
                    start: pc,
                    outs: vec![OutSlot::Char(pc)],
                })
            }
            Ast::Assert(a) => {
                let pc = self.push(Inst::Assert(*a, 0))?;
                Ok(Frag {
                    start: pc,
                    outs: vec![OutSlot::Assert(pc)],
                })
            }
            Ast::Concat(items) => {
                if items.is_empty() {
                    return self.emit(&Ast::Empty);
                }
                let mut acc = self.emit(&items[0])?;
                for item in &items[1..] {
                    let next = self.emit(item)?;
                    self.patch(acc.outs, next.start);
                    acc.outs = next.outs;
                }
                Ok(acc)
            }
            Ast::Alt(branches) => {
                if branches.is_empty() {
                    return self.emit(&Ast::Empty);
                }
                let mut acc = self.emit(&branches[0])?;
                for br in &branches[1..] {
                    let right = self.emit(br)?;
                    let split = self.push(Inst::Split(acc.start, right.start))?;
                    acc.outs.extend(right.outs);
                    acc.start = split;
                }
                Ok(acc)
            }
            Ast::Repeat { inner, min, max } => self.emit_repeat(inner, *min, *max),
        }
    }

    fn emit_repeat(
        &mut self,
        inner: &Ast,
        min: usize,
        max: Option<usize>,
    ) -> Result<Frag, RegexError> {
        let mut parts: Vec<Frag> = Vec::new();
        for _ in 0..min {
            parts.push(self.emit(inner)?);
        }
        match max {
            None => {
                let body = self.emit(inner)?;
                let split = self.push(Inst::Split(body.start, 0))?;
                self.patch(body.outs, split);
                parts.push(Frag {
                    start: split,
                    outs: vec![OutSlot::SplitB(split)],
                });
            }
            Some(hi) if hi > min => {
                for _ in min..hi {
                    let body = self.emit(inner)?;
                    let split = self.push(Inst::Split(body.start, 0))?;
                    let mut outs = body.outs;
                    outs.push(OutSlot::SplitB(split));
                    parts.push(Frag { start: split, outs });
                }
            }
            Some(_) => {}
        }
        if parts.is_empty() {
            return self.emit(&Ast::Empty);
        }
        let mut iter = parts.into_iter();
        let mut acc = iter.next().expect("non-empty parts");
        for next in iter {
            self.patch(acc.outs, next.start);
            acc.outs = next.outs;
        }
        Ok(acc)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    #[test]
    fn basic_regex_features_and_unicode_matching() {
        let re = MiniRegex::compile(r"rust|cargo|docs\.rs").unwrap();
        assert!(re.is_match("Reading Docs.RS manual"));
        assert!(re.is_match("cargo test --workspace"));
        assert!(!re.is_match("docsxrs"));

        let zh = MiniRegex::compile(r"第\d+章.*(论文|架构)").unwrap();
        assert!(zh.is_match("第12章 系统架构设计.docx"));
        assert!(!zh.is_match("目录与摘要.docx"));

        let anchored = MiniRegex::compile(r"^PR #\d{2,4}\b").unwrap();
        assert!(anchored.is_match("PR #1042 - fix panic hook"));
        assert!(!anchored.is_match("Merge PR #1042"));
        assert!(!anchored.is_match("PR #7"));

        let cs = MiniRegex::compile(r"(?-i)^Code\.exe$").unwrap();
        assert!(cs.is_match("Code.exe"));
        assert!(!cs.is_match("code.exe"));

        let cls = MiniRegex::compile(r"[^0-9]+-[a-f0-9]{4}").unwrap();
        assert!(cls.is_match("issue-1a2b"));
        assert!(!cls.is_match("1234-1a2b"));
    }

    #[test]
    fn redos_evil_patterns_finish_in_linear_microseconds() {
        let evil_input = format!("{}!", "a".repeat(200));
        for pat in [r"(a+)+b", r"^([a-z]+)*$", r"(a|aa)+b", r"(a*)*b"] {
            let re = MiniRegex::compile(pat).expect("compile evil pattern");
            let t0 = Instant::now();
            assert!(!re.is_match(&evil_input), "pattern `{pat}` should not match");
            let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
            assert!(
                elapsed_ms < 50.0,
                "ReDoS regression on `{pat}`: took {elapsed_ms:.2} ms"
            );
        }
    }

    #[test]
    fn rejects_oversized_complex_or_invalid_patterns_without_panicking() {
        assert!(matches!(
            MiniRegex::compile(""),
            Err(RegexError::EmptyPattern)
        ));
        assert!(matches!(
            MiniRegex::compile(&"a".repeat(MAX_PATTERN_BYTES + 1)),
            Err(RegexError::PatternTooLong { .. })
        ));
        assert!(matches!(
            MiniRegex::compile("((((((((((((((((((a))))))))))))))))))"),
            Err(RegexError::NestingTooDeep { .. })
        ));
        assert!(matches!(
            MiniRegex::compile("((a{25}){25})"),
            Err(RegexError::TooComplex { .. })
        ));
        assert!(MiniRegex::compile("[unclosed").is_err());
        assert!(MiniRegex::compile("(unclosed").is_err());
        assert!(MiniRegex::compile("*invalid").is_err());
        assert!(MiniRegex::compile(r"trailing\").is_err());
    }

    #[test]
    fn case_insensitive_char_class_ranges_preserve_raw_bounds() {
        // `[Z-a]` covers ASCII 90..=97 (`Z`, `[`, `\`, `]`, `^`, `_`, `` ` ``, `a`)
        let za = MiniRegex::compile(r"^[Z-a]$").expect("compile [Z-a]");
        for ch in ["Z", "z", "A", "a", "[", "_", "`"] {
            assert!(za.is_match(ch), "[Z-a] should match `{ch}`");
        }
        for ch in ["B", "b", "Y", "y", "0"] {
            assert!(!za.is_match(ch), "[Z-a] should not match `{ch}`");
        }

        // `[A-z]` must still include punctuation between `Z` and `a` (e.g. `_`)
        let az = MiniRegex::compile(r"^[A-z]+$").expect("compile [A-z]");
        assert!(az.is_match("Hello_World"));
        assert!(!az.is_match("Hello123"));

        // Case-sensitive mode must strictly match exact code points
        let cs = MiniRegex::compile(r"(?-i)^[Z-a]$").expect("compile (?-i)[Z-a]");
        assert!(cs.is_match("Z"));
        assert!(cs.is_match("_"));
        assert!(cs.is_match("a"));
        assert!(!cs.is_match("z"));
        assert!(!cs.is_match("A"));
    }

    #[test]
    fn truncated_input_does_not_falsely_match_end_anchor_or_word_boundary() {
        let mut long_input = "a".repeat(MAX_INPUT_CHARS);
        long_input.push('b');

        let re_end = MiniRegex::compile(r"^a+$").unwrap();
        assert!(!re_end.is_match(&long_input));

        let re_tail = MiniRegex::compile(r"a$").unwrap();
        assert!(!re_tail.is_match(&long_input));

        let re_boundary = MiniRegex::compile(r"a\b").unwrap();
        assert!(!re_boundary.is_match(&long_input));

        // Exact MAX_INPUT_CHARS without trailing chars MUST still match `$`
        let exact_input = "a".repeat(MAX_INPUT_CHARS);
        assert!(re_end.is_match(&exact_input));
        assert!(re_tail.is_match(&exact_input));
    }
}
