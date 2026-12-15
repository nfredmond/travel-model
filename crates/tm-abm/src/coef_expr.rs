//! The small arithmetic allowed in coefficient cells.
//!
//! ActivitySim evaluates each coefficient cell with Python,
//! `eval(str(x), {}, coefficients)` (`core/simulate.py:550`). In the bundled
//! pack the cells are names (6,508), numbers (487), and products such as
//! `2 * coef_x` (63). This evaluator covers numbers, names, unary `+` and `-`,
//! `+ - * /`, and parentheses, with Python's int and float rules. Anything
//! else is refused with the cell text in the message.
//!
//! Candidate to replace with the expression evaluator in `tm-expr` once that
//! crate lands; this one exists only so the loader does not depend on it.

use crate::error::{Error, Result, bail};

/// A Python number: `int` or `float`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Num {
    Int(i128),
    Float(f64),
}

impl Num {
    pub fn as_f64(self) -> f64 {
        match self {
            Num::Int(i) => i as f64,
            Num::Float(f) => f,
        }
    }
}

/// Evaluate `text` with `lookup` resolving names (the coefficients mapping).
pub fn eval(text: &str, lookup: &dyn Fn(&str) -> Option<f64>) -> Result<Num> {
    let tokens = lex(text).map_err(|e| e.context(format!("coefficient cell '{text}'")))?;
    let mut p = P {
        t: &tokens,
        i: 0,
        lookup,
    };
    let v = p
        .expr()
        .map_err(|e| e.context(format!("coefficient cell '{text}'")))?;
    if p.i != tokens.len() {
        bail!("coefficient cell '{text}': unexpected trailing input");
    }
    Ok(v)
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Num(Num),
    Name(String),
    Op(char),
}

fn lex(text: &str) -> Result<Vec<Tok>> {
    // Python's eval accepts leading spaces and tabs; a '#' starts a comment.
    let b: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == ' ' || c == '\t' || c == '\n' || c == '\r' {
            i += 1;
        } else if c == '#' {
            break;
        } else if c.is_ascii_digit() || (c == '.' && b.get(i + 1).is_some_and(char::is_ascii_digit))
        {
            let start = i;
            while i < b.len() && (b[i].is_ascii_digit() || b[i] == '.') {
                i += 1;
            }
            let mut is_float = b[start..i].contains(&'.');
            if i < b.len() && (b[i] == 'e' || b[i] == 'E') {
                let save = i;
                i += 1;
                if i < b.len() && (b[i] == '+' || b[i] == '-') {
                    i += 1;
                }
                if i < b.len() && b[i].is_ascii_digit() {
                    while i < b.len() && b[i].is_ascii_digit() {
                        i += 1;
                    }
                    is_float = true;
                } else {
                    i = save;
                }
            }
            let lit: String = b[start..i].iter().collect();
            if is_float {
                let v = crate::yaml::python_float(&lit)
                    .ok_or_else(|| Error::new(format!("bad number '{lit}'")))?;
                out.push(Tok::Num(Num::Float(v)));
            } else {
                if lit.len() > 1 && lit.starts_with('0') && lit.bytes().any(|d| d != b'0') {
                    bail!("'{lit}' is not a valid Python integer literal");
                }
                let v: i128 = lit
                    .parse()
                    .map_err(|_| Error::new(format!("bad integer '{lit}'")))?;
                out.push(Tok::Num(Num::Int(v)));
            }
        } else if c.is_alphabetic() || c == '_' {
            let start = i;
            while i < b.len() && (b[i].is_alphanumeric() || b[i] == '_') {
                i += 1;
            }
            out.push(Tok::Name(b[start..i].iter().collect()));
        } else if matches!(c, '+' | '-' | '*' | '/' | '(' | ')') {
            if c == '*' && b.get(i + 1) == Some(&'*') {
                bail!("'**' is not supported in coefficient cells");
            }
            if c == '/' && b.get(i + 1) == Some(&'/') {
                bail!("'//' is not supported in coefficient cells");
            }
            out.push(Tok::Op(c));
            i += 1;
        } else {
            bail!("unsupported character '{c}'");
        }
    }
    Ok(out)
}

struct P<'a> {
    t: &'a [Tok],
    i: usize,
    lookup: &'a dyn Fn(&str) -> Option<f64>,
}

impl P<'_> {
    fn peek_op(&self) -> Option<char> {
        match self.t.get(self.i) {
            Some(Tok::Op(c)) => Some(*c),
            _ => None,
        }
    }

    fn expr(&mut self) -> Result<Num> {
        let mut v = self.term()?;
        while let Some(op @ ('+' | '-')) = self.peek_op() {
            self.i += 1;
            let r = self.term()?;
            v = arith(v, op, r)?;
        }
        Ok(v)
    }

    fn term(&mut self) -> Result<Num> {
        let mut v = self.factor()?;
        while let Some(op @ ('*' | '/')) = self.peek_op() {
            self.i += 1;
            let r = self.factor()?;
            v = arith(v, op, r)?;
        }
        Ok(v)
    }

    fn factor(&mut self) -> Result<Num> {
        match self.t.get(self.i).cloned() {
            Some(Tok::Op('-')) => {
                self.i += 1;
                Ok(match self.factor()? {
                    Num::Int(i) => Num::Int(-i),
                    Num::Float(f) => Num::Float(-f),
                })
            }
            Some(Tok::Op('+')) => {
                self.i += 1;
                self.factor()
            }
            Some(Tok::Op('(')) => {
                self.i += 1;
                let v = self.expr()?;
                if self.peek_op() != Some(')') {
                    bail!("missing ')'");
                }
                self.i += 1;
                Ok(v)
            }
            Some(Tok::Num(n)) => {
                self.i += 1;
                Ok(n)
            }
            Some(Tok::Name(name)) => {
                self.i += 1;
                match name.as_str() {
                    "True" => Ok(Num::Int(1)),
                    "False" => Ok(Num::Int(0)),
                    _ => match (self.lookup)(&name) {
                        Some(v) => Ok(Num::Float(v)),
                        None => bail!("name '{name}' is not defined"),
                    },
                }
            }
            Some(t) => bail!("unexpected {t:?}"),
            None => bail!("unexpected end of input"),
        }
    }
}

/// Python's binary arithmetic on int and float.
fn arith(a: Num, op: char, b: Num) -> Result<Num> {
    Ok(match (a, b) {
        (Num::Int(x), Num::Int(y)) => match op {
            '+' => Num::Int(x + y),
            '-' => Num::Int(x - y),
            '*' => Num::Int(x * y),
            '/' => {
                if y == 0 {
                    bail!("division by zero");
                }
                // Python's int / int is correctly rounded; exact for the small
                // integers that can appear here.
                Num::Float(x as f64 / y as f64)
            }
            _ => unreachable!(),
        },
        (x, y) => {
            let (x, y) = (x.as_f64(), y.as_f64());
            match op {
                '+' => Num::Float(x + y),
                '-' => Num::Float(x - y),
                '*' => Num::Float(x * y),
                '/' => {
                    if y == 0.0 {
                        bail!("float division by zero");
                    }
                    Num::Float(x / y)
                }
                _ => unreachable!(),
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn coefs(name: &str) -> Option<f64> {
        match name {
            "coef_x" => Some(-0.0152),
            "coef_y" => Some(0.5),
            _ => None,
        }
    }

    #[test]
    fn names_numbers_products() {
        assert_eq!(eval("coef_x", &coefs).unwrap(), Num::Float(-0.0152));
        assert_eq!(eval(" coef_x", &coefs).unwrap(), Num::Float(-0.0152));
        assert_eq!(
            eval("2 * coef_x", &coefs).unwrap(),
            Num::Float(2.0 * -0.0152)
        );
        assert_eq!(eval("1", &coefs).unwrap(), Num::Int(1));
        assert_eq!(eval("-999", &coefs).unwrap(), Num::Int(-999));
        assert_eq!(eval("1.5e-3", &coefs).unwrap(), Num::Float(0.0015));
        assert_eq!(
            eval("(coef_x + coef_y) / 2", &coefs).unwrap(),
            Num::Float((-0.0152 + 0.5) / 2.0)
        );
        assert_eq!(eval("1 / 2", &coefs).unwrap(), Num::Float(0.5));
        assert!(eval("coef_z", &coefs).is_err());
        assert!(eval("coef_x ** 2", &coefs).is_err());
        assert!(eval("np.log(2)", &coefs).is_err());
        assert!(eval("2 coef_x", &coefs).is_err());
    }
}
