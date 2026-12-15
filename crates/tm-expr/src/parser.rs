//! Recursive-descent parser with Python's operator precedence.
//!
//! Two dialects share the grammar:
//!
//! - [`Dialect::Python`]: what `eval` sees in annotation rows and `@` rows.
//! - [`Dialect::Pandas`]: what `pandas.eval` sees in simulate rows without
//!   `@` and inside `.query('...')`. pandas' preparser turns `&` into `and`
//!   and `|` into `or` before parsing (`pandas/core/computation/expr.py`,
//!   `_replace_booleans`), so those operators take the precedence of `and`
//!   and `or`: `a & b == c` means `a & (b == c)`, unlike Python.

use std::rc::Rc;

use crate::ast::{BinOp, BoolOp, CmpOp, Comprehension, Expr, ExprKind, Span, UnaryOp};
use crate::error::ParseError;
use crate::lexer::{Tok, Token, tokenize};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialect {
    Python,
    Pandas,
}

/// Parse one expression.
pub fn parse(src: &str, dialect: Dialect) -> Result<Expr, ParseError> {
    let mut tokens = tokenize(src)?;
    if dialect == Dialect::Pandas {
        for t in &mut tokens {
            match t.tok {
                Tok::Op("&") => t.tok = Tok::Op("and"),
                Tok::Op("|") => t.tok = Tok::Op("or"),
                _ => {}
            }
        }
    }
    let mut p = Parser {
        tokens,
        pos: 0,
        dialect,
    };
    let e = p.parse_tuple_or_test()?;
    if !matches!(p.peek(), Tok::End) {
        return Err(ParseError::new(
            "unexpected text after the expression",
            p.span(),
        ));
    }
    Ok(e)
}

/// Positional and keyword arguments of a call.
type CallArgs = (Vec<Expr>, Vec<(String, Expr)>);

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    dialect: Dialect,
}

impl Parser {
    fn peek(&self) -> &Tok {
        &self.tokens[self.pos].tok
    }

    fn peek_at(&self, k: usize) -> &Tok {
        let i = (self.pos + k).min(self.tokens.len() - 1);
        &self.tokens[i].tok
    }

    fn span(&self) -> Span {
        self.tokens[self.pos].span
    }

    fn prev_span(&self) -> Span {
        self.tokens[self.pos.saturating_sub(1)].span
    }

    fn bump(&mut self) -> Token {
        let t = self.tokens[self.pos].clone();
        if self.pos < self.tokens.len() - 1 {
            self.pos += 1;
        }
        t
    }

    fn is_op(&self, op: &str) -> bool {
        matches!(self.peek(), Tok::Op(o) if *o == op)
    }

    fn eat(&mut self, op: &str) -> bool {
        if self.is_op(op) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, op: &str) -> Result<Span, ParseError> {
        if self.is_op(op) {
            Ok(self.bump().span)
        } else {
            Err(ParseError::new(&format!("expected '{op}'"), self.span()))
        }
    }

    fn name(&mut self) -> Result<String, ParseError> {
        match self.peek().clone() {
            Tok::Name(n) => {
                self.bump();
                Ok(n)
            }
            _ => Err(ParseError::new("expected a name", self.span())),
        }
    }

    /// `a, b` at the top level or inside brackets makes a tuple.
    fn parse_tuple_or_test(&mut self) -> Result<Expr, ParseError> {
        let first = self.parse_test()?;
        if !self.is_op(",") {
            return Ok(first);
        }
        let start = first.span;
        let mut items = vec![first];
        while self.eat(",") {
            if self.at_closer() {
                break;
            }
            items.push(self.parse_test()?);
        }
        let span = start.to(self.prev_span());
        Ok(Expr::new(ExprKind::Tuple(items), span))
    }

    fn at_closer(&self) -> bool {
        matches!(
            self.peek(),
            Tok::End | Tok::Op(")") | Tok::Op("]") | Tok::Op("}")
        )
    }

    /// `test`: lambda, or a conditional expression.
    fn parse_test(&mut self) -> Result<Expr, ParseError> {
        if self.is_op("lambda") {
            return self.parse_lambda();
        }
        let body = self.parse_or()?;
        if self.is_op("if") {
            self.bump();
            let test = self.parse_or()?;
            self.expect("else")?;
            let orelse = self.parse_test()?;
            let span = body.span.to(orelse.span);
            return Ok(Expr::new(
                ExprKind::IfExp {
                    test: Box::new(test),
                    body: Box::new(body),
                    orelse: Box::new(orelse),
                },
                span,
            ));
        }
        Ok(body)
    }

    fn parse_lambda(&mut self) -> Result<Expr, ParseError> {
        let start = self.expect("lambda")?;
        let mut params = Vec::new();
        if !self.is_op(":") {
            loop {
                params.push(self.name()?);
                if self.is_op("=") {
                    return Err(ParseError::new(
                        "lambda default arguments are not supported",
                        self.span(),
                    ));
                }
                if !self.eat(",") {
                    break;
                }
            }
        }
        self.expect(":")?;
        let body = self.parse_test()?;
        let span = start.to(body.span);
        Ok(Expr::new(
            ExprKind::Lambda {
                params,
                body: Rc::new(body),
            },
            span,
        ))
    }

    fn parse_or(&mut self) -> Result<Expr, ParseError> {
        let first = self.parse_and()?;
        if !self.is_op("or") {
            return Ok(first);
        }
        let mut values = vec![first];
        while self.eat("or") {
            values.push(self.parse_and()?);
        }
        let span = values[0].span.to(values[values.len() - 1].span);
        Ok(Expr::new(ExprKind::BoolOp(BoolOp::Or, values), span))
    }

    fn parse_and(&mut self) -> Result<Expr, ParseError> {
        let first = self.parse_not()?;
        if !self.is_op("and") {
            return Ok(first);
        }
        let mut values = vec![first];
        while self.eat("and") {
            values.push(self.parse_not()?);
        }
        let span = values[0].span.to(values[values.len() - 1].span);
        Ok(Expr::new(ExprKind::BoolOp(BoolOp::And, values), span))
    }

    fn parse_not(&mut self) -> Result<Expr, ParseError> {
        if self.is_op("not") {
            let start = self.bump().span;
            let operand = self.parse_not()?;
            let span = start.to(operand.span);
            return Ok(Expr::new(
                ExprKind::Unary(UnaryOp::Not, Box::new(operand)),
                span,
            ));
        }
        self.parse_comparison()
    }

    fn cmp_op(&mut self) -> Option<CmpOp> {
        let op = match self.peek() {
            Tok::Op("==") => CmpOp::Eq,
            Tok::Op("!=") => CmpOp::Ne,
            Tok::Op("<") => CmpOp::Lt,
            Tok::Op("<=") => CmpOp::Le,
            Tok::Op(">") => CmpOp::Gt,
            Tok::Op(">=") => CmpOp::Ge,
            Tok::Op("in") => CmpOp::In,
            Tok::Op("not") if matches!(self.peek_at(1), Tok::Op("in")) => {
                self.bump();
                CmpOp::NotIn
            }
            Tok::Op("is") => {
                if matches!(self.peek_at(1), Tok::Op("not")) {
                    self.bump();
                    CmpOp::IsNot
                } else {
                    CmpOp::Is
                }
            }
            _ => return None,
        };
        self.bump();
        Some(op)
    }

    fn parse_comparison(&mut self) -> Result<Expr, ParseError> {
        let first = self.parse_bitor()?;
        let mut rest = Vec::new();
        while let Some(op) = self.cmp_op() {
            rest.push((op, self.parse_bitor()?));
        }
        if rest.is_empty() {
            return Ok(first);
        }
        let span = first.span.to(rest[rest.len() - 1].1.span);
        Ok(Expr::new(ExprKind::Compare(Box::new(first), rest), span))
    }

    fn binary_level(
        &mut self,
        ops: &[(&str, BinOp)],
        next: fn(&mut Parser) -> Result<Expr, ParseError>,
    ) -> Result<Expr, ParseError> {
        let mut left = next(self)?;
        loop {
            let found = ops.iter().find(|(s, _)| self.is_op(s)).map(|(_, op)| *op);
            match found {
                Some(op) => {
                    self.bump();
                    let right = next(self)?;
                    let span = left.span.to(right.span);
                    left = Expr::new(ExprKind::Binary(op, Box::new(left), Box::new(right)), span);
                }
                None => return Ok(left),
            }
        }
    }

    fn parse_bitor(&mut self) -> Result<Expr, ParseError> {
        self.binary_level(&[("|", BinOp::BitOr)], Parser::parse_bitxor)
    }

    fn parse_bitxor(&mut self) -> Result<Expr, ParseError> {
        self.binary_level(&[("^", BinOp::BitXor)], Parser::parse_bitand)
    }

    fn parse_bitand(&mut self) -> Result<Expr, ParseError> {
        self.binary_level(&[("&", BinOp::BitAnd)], Parser::parse_arith)
    }

    fn parse_arith(&mut self) -> Result<Expr, ParseError> {
        self.binary_level(&[("+", BinOp::Add), ("-", BinOp::Sub)], Parser::parse_term)
    }

    fn parse_term(&mut self) -> Result<Expr, ParseError> {
        self.binary_level(
            &[
                ("*", BinOp::Mul),
                ("/", BinOp::Div),
                ("//", BinOp::FloorDiv),
                ("%", BinOp::Mod),
            ],
            Parser::parse_factor,
        )
    }

    fn parse_factor(&mut self) -> Result<Expr, ParseError> {
        let op = match self.peek() {
            Tok::Op("-") => UnaryOp::Neg,
            Tok::Op("+") => UnaryOp::Pos,
            Tok::Op("~") => UnaryOp::Invert,
            _ => return self.parse_power(),
        };
        let start = self.bump().span;
        let operand = self.parse_factor()?;
        let span = start.to(operand.span);
        Ok(Expr::new(ExprKind::Unary(op, Box::new(operand)), span))
    }

    fn parse_power(&mut self) -> Result<Expr, ParseError> {
        let base = self.parse_primary()?;
        if self.is_op("**") {
            self.bump();
            // Right associative, and the exponent may carry a unary sign.
            let exp = self.parse_factor()?;
            let span = base.span.to(exp.span);
            return Ok(Expr::new(
                ExprKind::Binary(BinOp::Pow, Box::new(base), Box::new(exp)),
                span,
            ));
        }
        Ok(base)
    }

    fn parse_primary(&mut self) -> Result<Expr, ParseError> {
        let mut e = self.parse_atom()?;
        loop {
            if self.is_op(".") {
                self.bump();
                let attr = self.name()?;
                let span = e.span.to(self.prev_span());
                e = Expr::new(ExprKind::Attribute(Box::new(e), attr), span);
            } else if self.is_op("(") {
                self.bump();
                let (args, kwargs) = self.parse_call_args()?;
                let end = self.expect(")")?;
                let span = e.span.to(end);
                e = Expr::new(
                    ExprKind::Call {
                        func: Box::new(e),
                        args,
                        kwargs,
                    },
                    span,
                );
            } else if self.is_op("[") {
                self.bump();
                let index = self.parse_subscript()?;
                let end = self.expect("]")?;
                let span = e.span.to(end);
                e = Expr::new(ExprKind::Subscript(Box::new(e), Box::new(index)), span);
            } else {
                return Ok(e);
            }
        }
    }

    fn parse_call_args(&mut self) -> Result<CallArgs, ParseError> {
        let mut args = Vec::new();
        let mut kwargs: Vec<(String, Expr)> = Vec::new();
        while !self.is_op(")") {
            if self.is_op("*") || self.is_op("**") {
                return Err(ParseError::new(
                    "argument unpacking is not supported",
                    self.span(),
                ));
            }
            let is_kw =
                matches!(self.peek(), Tok::Name(_)) && matches!(self.peek_at(1), Tok::Op("="));
            if is_kw {
                let name = self.name()?;
                self.bump(); // '='
                kwargs.push((name, self.parse_test()?));
            } else {
                if !kwargs.is_empty() {
                    return Err(ParseError::new(
                        "positional argument follows keyword argument",
                        self.span(),
                    ));
                }
                let arg = self.parse_test()?;
                if self.is_op("for") {
                    return Err(ParseError::new(
                        "generator expressions are not supported",
                        self.span(),
                    ));
                }
                args.push(arg);
            }
            if !self.eat(",") {
                break;
            }
        }
        Ok((args, kwargs))
    }

    fn parse_subscript(&mut self) -> Result<Expr, ParseError> {
        let first = self.parse_slice_item()?;
        if !self.is_op(",") {
            return Ok(first);
        }
        let start = first.span;
        let mut items = vec![first];
        while self.eat(",") {
            if self.is_op("]") {
                break;
            }
            items.push(self.parse_slice_item()?);
        }
        Ok(Expr::new(
            ExprKind::Tuple(items),
            start.to(self.prev_span()),
        ))
    }

    fn parse_slice_item(&mut self) -> Result<Expr, ParseError> {
        let start = self.span();
        let lower = if self.is_op(":") {
            None
        } else {
            Some(Box::new(self.parse_test()?))
        };
        if !self.is_op(":") {
            return Ok(*lower.expect("an item was parsed"));
        }
        self.bump();
        let upper = if self.is_op(":") || self.is_op("]") || self.is_op(",") {
            None
        } else {
            Some(Box::new(self.parse_test()?))
        };
        let step = if self.eat(":") {
            if self.is_op("]") || self.is_op(",") {
                None
            } else {
                Some(Box::new(self.parse_test()?))
            }
        } else {
            None
        };
        Ok(Expr::new(
            ExprKind::Slice(lower, upper, step),
            start.to(self.prev_span()),
        ))
    }

    fn parse_comprehension_clauses(&mut self) -> Result<Vec<Comprehension>, ParseError> {
        let mut generators = Vec::new();
        while self.is_op("for") {
            self.bump();
            let mut targets = Vec::new();
            let paren = self.eat("(");
            loop {
                targets.push(self.name()?);
                if !self.eat(",") {
                    break;
                }
                if self.is_op("in") || self.is_op(")") {
                    break;
                }
            }
            if paren {
                self.expect(")")?;
            }
            self.expect("in")?;
            let iter = self.parse_or()?;
            let mut ifs = Vec::new();
            while self.is_op("if") {
                self.bump();
                ifs.push(self.parse_or()?);
            }
            generators.push(Comprehension { targets, iter, ifs });
        }
        Ok(generators)
    }

    fn parse_atom(&mut self) -> Result<Expr, ParseError> {
        let t = self.bump();
        let span = t.span;
        let kind = match t.tok {
            Tok::Name(n) => ExprKind::Name(n),
            Tok::Int(v) => ExprKind::Int(v),
            Tok::Float(v) => ExprKind::Float(v),
            Tok::Str(s) => {
                // Adjacent string literals concatenate.
                let mut s = s;
                let mut end = span;
                while let Tok::Str(more) = self.peek().clone() {
                    end = self.bump().span;
                    s.push_str(&more);
                }
                return Ok(Expr::new(ExprKind::Str(s), span.to(end)));
            }
            Tok::Op("True") => ExprKind::Bool(true),
            Tok::Op("False") => ExprKind::Bool(false),
            Tok::Op("None") => ExprKind::NoneLit,
            Tok::Op("(") => {
                if self.is_op(")") {
                    let end = self.bump().span;
                    return Ok(Expr::new(ExprKind::Tuple(Vec::new()), span.to(end)));
                }
                let inner = self.parse_test()?;
                if self.is_op("for") {
                    return Err(ParseError::new(
                        "generator expressions are not supported",
                        self.span(),
                    ));
                }
                if self.is_op(",") {
                    let mut items = vec![inner];
                    while self.eat(",") {
                        if self.is_op(")") {
                            break;
                        }
                        items.push(self.parse_test()?);
                    }
                    let end = self.expect(")")?;
                    return Ok(Expr::new(ExprKind::Tuple(items), span.to(end)));
                }
                let end = self.expect(")")?;
                // Keep the parenthesized node, widened to cover the parentheses.
                return Ok(Expr::new(inner.kind, span.to(end)));
            }
            Tok::Op("[") => {
                let mut items = Vec::new();
                if !self.is_op("]") {
                    let first = self.parse_test()?;
                    if self.is_op("for") {
                        let generators = self.parse_comprehension_clauses()?;
                        let end = self.expect("]")?;
                        return Ok(Expr::new(
                            ExprKind::ListComp {
                                element: Box::new(first),
                                generators,
                            },
                            span.to(end),
                        ));
                    }
                    items.push(first);
                    while self.eat(",") {
                        if self.is_op("]") {
                            break;
                        }
                        items.push(self.parse_test()?);
                    }
                }
                let end = self.expect("]")?;
                return Ok(Expr::new(ExprKind::List(items), span.to(end)));
            }
            Tok::Op("{") => {
                let mut items = Vec::new();
                if !self.is_op("}") {
                    let key = self.parse_test()?;
                    if !self.is_op(":") {
                        return Err(ParseError::new(
                            "set literals are not supported",
                            self.span(),
                        ));
                    }
                    self.bump();
                    let value = self.parse_test()?;
                    if self.is_op("for") {
                        let generators = self.parse_comprehension_clauses()?;
                        let end = self.expect("}")?;
                        return Ok(Expr::new(
                            ExprKind::DictComp {
                                key: Box::new(key),
                                value: Box::new(value),
                                generators,
                            },
                            span.to(end),
                        ));
                    }
                    items.push((key, value));
                    while self.eat(",") {
                        if self.is_op("}") {
                            break;
                        }
                        let k = self.parse_test()?;
                        self.expect(":")?;
                        let v = self.parse_test()?;
                        items.push((k, v));
                    }
                }
                let end = self.expect("}")?;
                return Ok(Expr::new(ExprKind::Dict(items), span.to(end)));
            }
            Tok::Op("@") if self.dialect == Dialect::Pandas => {
                // pandas' `@name` refers to a local variable; it is kept as a
                // name with the '@' so the evaluator resolves it outside the
                // frame's columns.
                let name = self.name()?;
                return Ok(Expr::new(
                    ExprKind::Name(format!("@{name}")),
                    span.to(self.prev_span()),
                ));
            }
            Tok::Op("@") => {
                return Err(ParseError::new(
                    "a leading '@' is not part of the expression (strip it before parsing)",
                    span,
                ));
            }
            Tok::End => return Err(ParseError::new("unexpected end of expression", span)),
            Tok::Op(op) => {
                return Err(ParseError::new(&format!("unexpected '{op}'"), span));
            }
        };
        Ok(Expr::new(kind, span))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn py(s: &str) -> Expr {
        parse(s, Dialect::Python).unwrap_or_else(|e| panic!("{s}: {e}"))
    }

    #[test]
    fn precedence_of_python_operators() {
        // a & b == c is (a & b) == c in Python.
        let e = py("a & b == c");
        assert!(
            matches!(e.kind, ExprKind::Compare(ref l, _) if matches!(l.kind, ExprKind::Binary(BinOp::BitAnd, ..)))
        );
        // -x ** 2 is -(x ** 2).
        let e = py("-x ** 2");
        assert!(
            matches!(e.kind, ExprKind::Unary(UnaryOp::Neg, ref inner) if matches!(inner.kind, ExprKind::Binary(BinOp::Pow, ..)))
        );
        // not a == b is not (a == b).
        let e = py("not a == b");
        assert!(
            matches!(e.kind, ExprKind::Unary(UnaryOp::Not, ref inner) if matches!(inner.kind, ExprKind::Compare(..)))
        );
        // 2 ** 3 ** 2 is right associative.
        let e = py("2 ** 3 ** 2");
        assert!(
            matches!(e.kind, ExprKind::Binary(BinOp::Pow, _, ref r) if matches!(r.kind, ExprKind::Binary(BinOp::Pow, ..)))
        );
    }

    #[test]
    fn pandas_dialect_gives_ampersand_boolean_precedence() {
        let e = parse("a & b == c", Dialect::Pandas).unwrap();
        match e.kind {
            ExprKind::BoolOp(BoolOp::And, ref values) => {
                assert!(matches!(values[1].kind, ExprKind::Compare(..)));
            }
            other => panic!("expected and, got {other:?}"),
        }
    }

    #[test]
    fn constructs_from_the_specs() {
        py("skim_od[('SOVTOLL_TIME', 'AM')] + skim_do[('SOVTOLL_TIME', 'PM')]");
        py(
            "lambda query, persons, households: persons.query(query).groupby('household_id').size()",
        );
        py("{k: v for k, v in setting('household_median_value_of_time').items()}");
        py("df.number_of_participants if _DF_IS_TOUR else 1");
        py("'tour_type' in df.columns");
        py("pd.cut(x, bins=[-np.inf, 30, 60, 100, np.inf], labels=[1, 2, 3, 4]).astype(int)");
        py("x[1:3]");
        py("x.iloc[:, 0]");
        py("a not in b and c is not None");
        py("1 # (2)");
        let e = py("(a)");
        assert_eq!(e.span, Span::new(0, 3));
    }

    #[test]
    fn errors_name_the_problem() {
        assert!(
            parse("f'x'", Dialect::Python)
                .unwrap_err()
                .message
                .contains("f-strings")
        );
        assert!(parse("a +", Dialect::Python).is_err());
        assert!(parse("(a", Dialect::Python).is_err());
        assert!(parse("a b", Dialect::Python).is_err());
    }
}
