//! Dependency-free matcher for the portable regex subset used by JSON
//! Schema `pattern` keywords.
//!
//! Supported syntax: literals, `.`, character classes (`[abc]`, `[^a-z]`,
//! ranges, `\d`/`\w`/`\s` and their negations), grouping `(...)` and
//! `(?:...)`, alternation `|`, quantifiers `*`, `+`, `?`, `{m}`, `{m,}`,
//! `{m,n}` (greedy or lazy), and the anchors `^` and `$`. Matching is
//! unanchored unless the pattern uses anchors, mirroring ECMAScript
//! `RegExp.prototype.test`.
//!
//! Unsupported constructs (lookaround, backreferences, named groups,
//! Unicode property escapes, inline flags) return an error instead of being
//! silently reinterpreted. Patterns are bounded in length and compiled to an
//! NFA simulated over the input, so matching cannot backtrack
//! catastrophically.

const MAX_PATTERN_CHARS: usize = 512;
const MAX_REPEAT: usize = 256;
const MAX_STATES: usize = 4096;

/// Returns whether `pattern` matches anywhere in `text`.
pub(crate) fn is_match(pattern: &str, text: &str) -> Result<bool, String> {
    if pattern.chars().count() > MAX_PATTERN_CHARS {
        return Err(format!("pattern exceeds {MAX_PATTERN_CHARS} code points"));
    }
    let ast = Parser::new(pattern).parse()?;
    let mut compiler = Compiler::default();
    let (start, end) = compiler.compile(&ast)?;
    let match_state = compiler.new_state(State::Match)?;
    compiler.patch_epsilon(end, match_state)?;
    let states = &compiler.states;
    let chars: Vec<char> = text.chars().collect();
    let len = chars.len();

    let mut current = BTreeSet::new();
    add_closure(states, start, 0, len, &mut current);
    for (pos, &ch) in chars.iter().enumerate() {
        if current.contains(&match_state) {
            return Ok(true);
        }
        let mut next = BTreeSet::new();
        for &state in &current {
            if let State::Char(atom, target) = &states[state]
                && atom.matches(ch)
            {
                add_closure(states, *target, pos + 1, len, &mut next);
            }
        }
        // Unanchored search: allow a fresh match attempt at every position.
        add_closure(states, start, pos + 1, len, &mut next);
        current = next;
    }
    Ok(current.contains(&match_state))
}

use std::collections::BTreeSet;

#[derive(Clone, Debug)]
enum Regex {
    Empty,
    Atom(Atom),
    Concat(Vec<Regex>),
    Alt(Vec<Regex>),
    Repeat {
        inner: Box<Regex>,
        min: usize,
        max: Option<usize>,
    },
    Group(Box<Regex>),
    StartAnchor,
    EndAnchor,
}

#[derive(Clone, Debug)]
enum Atom {
    Literal(char),
    Any,
    Shorthand(Shorthand),
    Class {
        negated: bool,
        ranges: Vec<(char, char)>,
        shorthands: Vec<Shorthand>,
    },
}

impl Atom {
    fn matches(&self, ch: char) -> bool {
        match self {
            Self::Literal(expected) => ch == *expected,
            Self::Any => ch != '\n' && ch != '\r',
            Self::Shorthand(shorthand) => shorthand.matches(ch),
            Self::Class {
                negated,
                ranges,
                shorthands,
            } => {
                let hit = ranges.iter().any(|(start, end)| *start <= ch && ch <= *end)
                    || shorthands.iter().any(|shorthand| shorthand.matches(ch));
                if *negated { !hit } else { hit }
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Shorthand {
    Digit,
    NotDigit,
    Word,
    NotWord,
    Space,
    NotSpace,
}

impl Shorthand {
    fn matches(self, ch: char) -> bool {
        match self {
            Self::Digit => ch.is_ascii_digit(),
            Self::NotDigit => !ch.is_ascii_digit(),
            Self::Word => ch.is_ascii_alphanumeric() || ch == '_',
            Self::NotWord => !(ch.is_ascii_alphanumeric() || ch == '_'),
            Self::Space => ch.is_whitespace(),
            Self::NotSpace => !ch.is_whitespace(),
        }
    }
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
}

impl Parser {
    fn new(pattern: &str) -> Self {
        Self {
            chars: pattern.chars().collect(),
            pos: 0,
        }
    }

    fn parse(mut self) -> Result<Regex, String> {
        let regex = self.parse_alternation()?;
        if self.pos != self.chars.len() {
            return Err(format!("unexpected `{}`", self.chars[self.pos]));
        }
        Ok(regex)
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += 1;
        Some(ch)
    }

    fn parse_alternation(&mut self) -> Result<Regex, String> {
        let mut branches = vec![self.parse_concat()?];
        while self.peek() == Some('|') {
            self.pos += 1;
            branches.push(self.parse_concat()?);
        }
        if branches.len() == 1 {
            Ok(branches.pop().expect("one branch"))
        } else {
            Ok(Regex::Alt(branches))
        }
    }

    fn parse_concat(&mut self) -> Result<Regex, String> {
        let mut items = Vec::new();
        while let Some(ch) = self.peek() {
            if ch == '|' || ch == ')' {
                break;
            }
            items.push(self.parse_quantified()?);
        }
        match items.len() {
            0 => Ok(Regex::Empty),
            1 => Ok(items.pop().expect("one item")),
            _ => Ok(Regex::Concat(items)),
        }
    }

    fn parse_quantified(&mut self) -> Result<Regex, String> {
        let atom = self.parse_atom()?;
        let Some(ch) = self.peek() else {
            return Ok(atom);
        };
        let (min, max) = match ch {
            '*' => {
                self.pos += 1;
                (0, None)
            }
            '+' => {
                self.pos += 1;
                (1, None)
            }
            '?' => {
                self.pos += 1;
                (0, Some(1))
            }
            '{' => {
                let save = self.pos;
                match self.parse_braced_quantifier() {
                    Ok(bounds) => bounds,
                    Err(error) => {
                        if self.pos == save {
                            return Err(error);
                        }
                        return Err(error);
                    }
                }
            }
            _ => return Ok(atom),
        };
        // Lazy quantifiers match the same language; consume the modifier.
        if self.peek() == Some('?') {
            self.pos += 1;
        }
        Ok(Regex::Repeat {
            inner: Box::new(atom),
            min,
            max,
        })
    }

    fn parse_braced_quantifier(&mut self) -> Result<(usize, Option<usize>), String> {
        debug_assert_eq!(self.peek(), Some('{'));
        self.pos += 1;
        let min = self.parse_decimal()?;
        let max = match self.peek() {
            Some('}') => {
                self.pos += 1;
                Some(min)
            }
            Some(',') => {
                self.pos += 1;
                if self.peek() == Some('}') {
                    self.pos += 1;
                    None
                } else {
                    let max = self.parse_decimal()?;
                    if self.peek() != Some('}') {
                        return Err("unterminated `{m,n}` quantifier".into());
                    }
                    self.pos += 1;
                    Some(max)
                }
            }
            _ => return Err("malformed `{m,n}` quantifier".into()),
        };
        if min > MAX_REPEAT || max.is_some_and(|max| max > MAX_REPEAT) {
            return Err(format!("quantifier exceeds {MAX_REPEAT} repetitions"));
        }
        if let Some(max) = max
            && max < min
        {
            return Err("quantifier maximum is less than minimum".into());
        }
        Ok((min, max))
    }

    fn parse_decimal(&mut self) -> Result<usize, String> {
        let start = self.pos;
        let mut value = 0usize;
        while let Some(ch) = self.peek() {
            let Some(digit) = ch.to_digit(10) else {
                break;
            };
            self.pos += 1;
            value = value
                .checked_mul(10)
                .and_then(|value| value.checked_add(digit as usize))
                .ok_or_else(|| "quantifier is too large".to_owned())?;
        }
        if self.pos == start {
            return Err("expected a decimal quantifier".into());
        }
        Ok(value)
    }

    fn parse_atom(&mut self) -> Result<Regex, String> {
        let Some(ch) = self.bump() else {
            return Err("unexpected end of pattern".into());
        };
        match ch {
            '(' => {
                if self.peek() == Some('?') {
                    self.pos += 1;
                    if self.peek() == Some(':') {
                        self.pos += 1;
                    } else {
                        return Err("unsupported group syntax `(?`".into());
                    }
                }
                let inner = self.parse_alternation()?;
                if self.bump() != Some(')') {
                    return Err("unclosed group".into());
                }
                Ok(Regex::Group(Box::new(inner)))
            }
            '[' => self.parse_class(),
            '.' => Ok(Regex::Atom(Atom::Any)),
            '^' => Ok(Regex::StartAnchor),
            '$' => Ok(Regex::EndAnchor),
            '\\' => self.parse_escape_atom(),
            '*' | '+' | '?' => Err(format!("quantifier `{ch}` has no target")),
            '{' => Err("quantifier `{` has no target".into()),
            ')' => Err("unmatched `)`".into()),
            other => Ok(Regex::Atom(Atom::Literal(other))),
        }
    }

    fn parse_escape_atom(&mut self) -> Result<Regex, String> {
        let Some(ch) = self.bump() else {
            return Err("trailing backslash in pattern".into());
        };
        match ch {
            'd' => Ok(Regex::Atom(Atom::Shorthand(Shorthand::Digit))),
            'D' => Ok(Regex::Atom(Atom::Shorthand(Shorthand::NotDigit))),
            'w' => Ok(Regex::Atom(Atom::Shorthand(Shorthand::Word))),
            'W' => Ok(Regex::Atom(Atom::Shorthand(Shorthand::NotWord))),
            's' => Ok(Regex::Atom(Atom::Shorthand(Shorthand::Space))),
            'S' => Ok(Regex::Atom(Atom::Shorthand(Shorthand::NotSpace))),
            'n' => Ok(Regex::Atom(Atom::Literal('\n'))),
            'r' => Ok(Regex::Atom(Atom::Literal('\r'))),
            't' => Ok(Regex::Atom(Atom::Literal('\t'))),
            'b' | 'B' => Err("word boundaries are not supported".into()),
            'p' | 'P' => Err("Unicode property escapes are not supported".into()),
            'u' => Err("Unicode code point escapes are not supported".into()),
            '0'..='9' => Err("backreferences are not supported".into()),
            other => Ok(Regex::Atom(Atom::Literal(other))),
        }
    }

    fn parse_class(&mut self) -> Result<Regex, String> {
        let negated = if self.peek() == Some('^') {
            self.pos += 1;
            true
        } else {
            false
        };
        let mut ranges = Vec::new();
        let mut shorthands = Vec::new();
        let mut first = true;
        loop {
            let Some(ch) = self.peek() else {
                return Err("unterminated character class".into());
            };
            if ch == ']' && !first {
                self.pos += 1;
                break;
            }
            first = false;
            match self.parse_class_item()? {
                ClassItem::Shorthand(shorthand) => shorthands.push(shorthand),
                ClassItem::Char(start) => {
                    if self.peek() == Some('-')
                        && self
                            .chars
                            .get(self.pos + 1)
                            .is_some_and(|next| *next != ']')
                    {
                        self.pos += 1;
                        let end = match self.parse_class_item()? {
                            ClassItem::Char(end) => end,
                            ClassItem::Shorthand(_) => {
                                return Err("character class range cannot end in a class".into());
                            }
                        };
                        if end < start {
                            return Err("character class range is out of order".into());
                        }
                        ranges.push((start, end));
                    } else {
                        ranges.push((start, start));
                    }
                }
            }
        }
        Ok(Regex::Atom(Atom::Class {
            negated,
            ranges,
            shorthands,
        }))
    }

    fn parse_class_item(&mut self) -> Result<ClassItem, String> {
        let Some(ch) = self.bump() else {
            return Err("unterminated character class".into());
        };
        if ch != '\\' {
            return Ok(ClassItem::Char(ch));
        }
        let Some(escaped) = self.bump() else {
            return Err("trailing backslash in character class".into());
        };
        match escaped {
            'd' => Ok(ClassItem::Shorthand(Shorthand::Digit)),
            'D' => Ok(ClassItem::Shorthand(Shorthand::NotDigit)),
            'w' => Ok(ClassItem::Shorthand(Shorthand::Word)),
            'W' => Ok(ClassItem::Shorthand(Shorthand::NotWord)),
            's' => Ok(ClassItem::Shorthand(Shorthand::Space)),
            'S' => Ok(ClassItem::Shorthand(Shorthand::NotSpace)),
            'n' => Ok(ClassItem::Char('\n')),
            'r' => Ok(ClassItem::Char('\r')),
            't' => Ok(ClassItem::Char('\t')),
            'b' => Ok(ClassItem::Char('\u{0008}')),
            'p' | 'P' => Err("Unicode property escapes are not supported".into()),
            'u' => Err("Unicode code point escapes are not supported".into()),
            '0'..='9' => Err("backreferences are not supported".into()),
            other => Ok(ClassItem::Char(other)),
        }
    }
}

enum ClassItem {
    Char(char),
    Shorthand(Shorthand),
}

#[derive(Clone, Debug)]
enum State {
    Epsilon(Option<usize>),
    Split(usize, usize),
    Char(Atom, usize),
    AssertStart(usize),
    AssertEnd(usize),
    Match,
}

#[derive(Default)]
struct Compiler {
    states: Vec<State>,
}

impl Compiler {
    fn new_state(&mut self, state: State) -> Result<usize, String> {
        if self.states.len() >= MAX_STATES {
            return Err("pattern produces too many states".into());
        }
        let index = self.states.len();
        self.states.push(state);
        Ok(index)
    }

    fn patch_epsilon(&mut self, state: usize, target: usize) -> Result<(), String> {
        match self.states.get_mut(state) {
            Some(State::Epsilon(next)) => {
                *next = Some(target);
                Ok(())
            }
            _ => Err("internal pattern compilation error".into()),
        }
    }

    /// Compiles `regex` into an NFA fragment `(start, end)` where `end` is a
    /// patchable epsilon state.
    fn compile(&mut self, regex: &Regex) -> Result<(usize, usize), String> {
        match regex {
            Regex::Empty => {
                let state = self.new_state(State::Epsilon(None))?;
                Ok((state, state))
            }
            Regex::Atom(atom) => {
                let end = self.new_state(State::Epsilon(None))?;
                let start = self.new_state(State::Char(atom.clone(), end))?;
                Ok((start, end))
            }
            Regex::StartAnchor => {
                let end = self.new_state(State::Epsilon(None))?;
                let start = self.new_state(State::AssertStart(end))?;
                Ok((start, end))
            }
            Regex::EndAnchor => {
                let end = self.new_state(State::Epsilon(None))?;
                let start = self.new_state(State::AssertEnd(end))?;
                Ok((start, end))
            }
            Regex::Group(inner) => self.compile(inner),
            Regex::Concat(items) => {
                let mut iter = items.iter();
                let Some(first) = iter.next() else {
                    return self.compile(&Regex::Empty);
                };
                let (start, mut end) = self.compile(first)?;
                for item in iter {
                    let (next_start, next_end) = self.compile(item)?;
                    self.patch_epsilon(end, next_start)?;
                    end = next_end;
                }
                Ok((start, end))
            }
            Regex::Alt(branches) => {
                let mut branches = branches.iter();
                let Some(first) = branches.next() else {
                    return self.compile(&Regex::Empty);
                };
                let (first_start, first_end) = self.compile(first)?;
                let mut starts = vec![first_start];
                let mut ends = vec![first_end];
                for branch in branches {
                    let (start, end) = self.compile(branch)?;
                    starts.push(start);
                    ends.push(end);
                }
                let end = self.new_state(State::Epsilon(None))?;
                for state in ends {
                    self.patch_epsilon(state, end)?;
                }
                let mut split = starts.pop().expect("at least one branch");
                while let Some(other) = starts.pop() {
                    split = self.new_state(State::Split(other, split))?;
                }
                Ok((split, end))
            }
            Regex::Repeat { inner, min, max } => self.compile_repeat(inner, *min, *max),
        }
    }

    fn compile_repeat(
        &mut self,
        inner: &Regex,
        min: usize,
        max: Option<usize>,
    ) -> Result<(usize, usize), String> {
        let mut fragment: Option<(usize, usize)> = None;
        for _ in 0..min {
            let (start, end) = self.compile(inner)?;
            fragment = Some(self.concat_fragments(fragment, (start, end))?);
        }
        match max {
            Some(max) => {
                for _ in min..max {
                    let optional = self.compile_optional(inner)?;
                    fragment = Some(self.concat_fragments(fragment, optional)?);
                }
            }
            None => {
                let star = self.compile_star(inner)?;
                fragment = Some(self.concat_fragments(fragment, star)?);
            }
        }
        match fragment {
            Some(fragment) => Ok(fragment),
            None => self.compile(&Regex::Empty),
        }
    }

    fn concat_fragments(
        &mut self,
        left: Option<(usize, usize)>,
        right: (usize, usize),
    ) -> Result<(usize, usize), String> {
        match left {
            None => Ok(right),
            Some((start, end)) => {
                self.patch_epsilon(end, right.0)?;
                Ok((start, right.1))
            }
        }
    }

    fn compile_optional(&mut self, inner: &Regex) -> Result<(usize, usize), String> {
        let (inner_start, inner_end) = self.compile(inner)?;
        let end = self.new_state(State::Epsilon(None))?;
        self.patch_epsilon(inner_end, end)?;
        let split = self.new_state(State::Split(inner_start, end))?;
        Ok((split, end))
    }

    fn compile_star(&mut self, inner: &Regex) -> Result<(usize, usize), String> {
        let (inner_start, inner_end) = self.compile(inner)?;
        let end = self.new_state(State::Epsilon(None))?;
        let split = self.new_state(State::Split(inner_start, end))?;
        self.patch_epsilon(inner_end, split)?;
        Ok((split, end))
    }
}

fn add_closure(
    states: &[State],
    start: usize,
    pos: usize,
    len: usize,
    output: &mut BTreeSet<usize>,
) {
    let mut stack = vec![start];
    let mut visited = BTreeSet::new();
    while let Some(index) = stack.pop() {
        if !visited.insert(index) {
            continue;
        }
        let Some(state) = states.get(index) else {
            continue;
        };
        match state {
            State::Epsilon(Some(next)) => stack.push(*next),
            State::Epsilon(None) => {}
            State::Split(left, right) => {
                stack.push(*left);
                stack.push(*right);
            }
            State::AssertStart(next) => {
                if pos == 0 {
                    stack.push(*next);
                }
            }
            State::AssertEnd(next) => {
                if pos == len {
                    stack.push(*next);
                }
            }
            State::Char(_, _) | State::Match => {
                output.insert(index);
            }
        }
    }
}
