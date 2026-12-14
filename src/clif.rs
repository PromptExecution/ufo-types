//! A small reusable CLIF abstract syntax and deterministic renderer.
//!
//! Names render as enclosed names and string literals as quoted strings. This
//! subset does not parse CLIF or assign meanings to the names it emits.
use serde::{Deserialize, Serialize};
use std::fmt::{self, Display, Formatter};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Term {
    /// A name, including a quantified variable.
    Name(String),
    /// A CL text-string literal.
    String(String),
    Function {
        name: String,
        arguments: Vec<Term>,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Sentence {
    Atom {
        predicate: String,
        arguments: Vec<Term>,
    },
    Equal(Term, Term),
    Not(Box<Sentence>),
    And(Vec<Sentence>),
    Or(Vec<Sentence>),
    Implies(Box<Sentence>, Box<Sentence>),
    Forall {
        variables: Vec<String>,
        body: Box<Sentence>,
    },
    Exists {
        variables: Vec<String>,
        body: Box<Sentence>,
    },
}
/// A CL text, in sentence order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Text {
    pub sentences: Vec<Sentence>,
}
fn quoted(f: &mut Formatter<'_>, s: &str, quote: char) -> fmt::Result {
    if s.chars().any(|c| {
        (c.is_control() && !matches!(c, '\t' | '\n' | '\r')) || (quote == '"' && c == '\\')
    }) {
        return Err(fmt::Error);
    }
    write!(f, "{quote}")?;
    for c in s.chars() {
        if c == quote || c == '\\' {
            write!(f, "\\")?;
        }
        write!(f, "{c}")?;
    }
    write!(f, "{quote}")
}
impl Display for Term {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Name(n) => quoted(f, n, '"'),
            Self::String(s) => quoted(f, s, '\''),
            Self::Function { name, arguments } => {
                write!(f, "(")?;
                quoted(f, name, '"')?;
                for a in arguments {
                    write!(f, " {a}")?;
                }
                write!(f, ")")
            }
        }
    }
}
impl Display for Sentence {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Atom {
                predicate,
                arguments,
            } => {
                write!(f, "(")?;
                quoted(f, predicate, '"')?;
                for a in arguments {
                    write!(f, " {a}")?;
                }
                write!(f, ")")
            }
            Self::Equal(a, b) => write!(f, "(= {a} {b})"),
            Self::Not(s) => write!(f, "(not {s})"),
            Self::And(ss) | Self::Or(ss) => {
                write!(
                    f,
                    "({}",
                    if matches!(self, Self::And(_)) {
                        "and"
                    } else {
                        "or"
                    }
                )?;
                for s in ss {
                    write!(f, " {s}")?;
                }
                write!(f, ")")
            }
            Self::Implies(a, b) => write!(f, "(if {a} {b})"),
            Self::Forall { variables, body } | Self::Exists { variables, body } => {
                if variables.is_empty() {
                    return Err(fmt::Error);
                }
                write!(
                    f,
                    "({} (",
                    if matches!(self, Self::Forall { .. }) {
                        "forall"
                    } else {
                        "exists"
                    }
                )?;
                for (i, v) in variables.iter().enumerate() {
                    if i > 0 {
                        write!(f, " ")?;
                    }
                    quoted(f, v, '"')?;
                }
                write!(f, ") {body})")
            }
        }
    }
}
impl Display for Text {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        for s in &self.sentences {
            writeln!(f, "{s}")?;
        }
        Ok(())
    }
}

impl Text {
    /// Renders CLIF, rejecting characters or forms outside this subset.
    pub fn render(&self) -> Result<String, fmt::Error> {
        use std::fmt::Write;
        let mut output = String::new();
        write!(&mut output, "{self}")?;
        Ok(output)
    }
}
