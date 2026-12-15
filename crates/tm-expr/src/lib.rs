//! Parser and evaluator for the Python expressions in ActivitySim 1.6.0
//! spec files.
//!
//! ActivitySim's model specs are CSV files whose cells are Python
//! expressions. This crate runs those files as written and reproduces the
//! numeric type of every result, because ActivitySim's results depend on it
//! (see `docs/dtype-census.md`).
//!
//! - [`parser`]: the expression grammar, in a Python dialect and the pandas
//!   `eval`/`query` dialect.
//! - [`eval`]: the Python-`eval` evaluator, with NumPy 2 (NEP 50) promotion.
//! - [`numexpr`]: the pandas-`eval` evaluator, with numexpr's computation
//!   types and pandas' result casts.
//! - [`host`]: what the caller supplies (tables, constants, settings, skims,
//!   random draws, helper functions).
//! - [`assign`], [`simulate`], [`interaction`]: the row semantics of
//!   annotation, simulate, and interaction specs.
//! - [`spec`]: reading spec CSV files the way pandas reads them.
//!
//! # Use
//!
//! The caller reads a spec, implements [`Host`] to supply what the
//! expressions can see, and evaluates:
//!
//! - annotation specs: [`spec::assignment_rows`], then
//!   [`assign::assign_variables`] (or [`assign::Assigner`] row by row);
//! - simulate specs: [`spec::model_spec`], [`simulate::eval_coefficients`],
//!   [`simulate::eval_utilities_rows`] for the raw results and the float64
//!   expression-values matrix, and [`simulate::utilities`];
//! - interaction specs: [`spec::model_spec`], [`simulate::eval_coefficients`],
//!   then [`interaction::eval_interaction_utilities`] with one
//!   `(expression, coefficient)` pair per row.
//!
//! ```
//! use std::rc::Rc;
//! use tm_core::table::{Column, DType};
//! use tm_expr::{Host, Value, assign, spec};
//! use tm_expr::value::{Frame, Index};
//!
//! /// The host binds `persons` and one constant.
//! struct MyHost(Rc<Frame>);
//! impl Host for MyHost {
//!     fn resolve(&self, name: &str) -> Option<Value> {
//!         match name {
//!             "persons" => Some(Value::Frame(self.0.clone())),
//!             "GRADE_SCHOOL_MAX_AGE" => Some(Value::Int(14)),
//!             _ => None,
//!         }
//!     }
//! }
//!
//! let csv = "Description,Target,Expression\n\
//!            ,adult,persons.age >= 18\n\
//!            ,_kid,persons.age <= GRADE_SCHOOL_MAX_AGE\n\
//!            ,kid_x2,\"np.where(_kid, 2, 0).astype(np.int8)\"\n";
//! let rows = spec::assignment_rows(&spec::parse_csv(csv).unwrap()).unwrap();
//!
//! let mut persons = Frame::new(Index::new(Some("person_id"), vec![1, 2, 3]));
//! persons.set("age", Column::I8(vec![8, 30, 17]));
//! let persons = Rc::new(persons);
//!
//! let mut host = MyHost(persons.clone());
//! let (out, raw) = assign::assign_variables(&mut host, &rows, persons, None).unwrap();
//! assert_eq!(out.names, ["adult", "kid_x2"]);
//! assert_eq!(out.column("kid_x2"), Some(&Column::I8(vec![2, 0, 0])));
//! assert_eq!(out.column("adult").unwrap().dtype(), DType::Bool);
//! assert_eq!(raw.len(), 3);
//! ```

pub mod array;
pub mod assign;
pub mod ast;
pub mod dtype;
pub mod error;
pub mod eval;
pub mod host;
pub mod interaction;
/// Tokenize before parsing when a caller needs to bound expression complexity.
pub mod lexer;
mod methods;
pub mod numexpr;
pub mod parser;
pub mod simulate;
pub mod spec;
pub mod value;

pub use error::{ErrorKind, EvalError, ParseError};
pub use host::{Host, SkimKey, SkimSource};
pub use methods::reindex_values;
pub use parser::{Dialect, parse};
pub use value::{Frame, Index, Series, Value};
