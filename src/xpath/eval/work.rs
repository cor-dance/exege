// Expressions that wait for the values of several others, one after
// another: node constructors, and most of what XQuery adds.
//
// None of them evaluates anything. A `Work` returns the expression that
// it needs next, and the evaluator's loop gives it the value.
use super::run::Cx;
use super::*;

/// What a [`Work`] needs next.
pub(crate) enum Stage<'a, 'd, 'g> {
    /// The value of an expression.
    Eval(&'a Expr, Cx<'a, 'd, 'g>),
    /// Nothing: the value is that of this expression.
    #[cfg(feature = "xquery")]
    Last(&'a Expr, Cx<'a, 'd, 'g>),
    /// Nothing: this is the value.
    Done(Sequence),
}

pub(crate) trait Work<'a, 'd, 'g> {
    /// Takes the value of the last expression, or `None` to start.
    fn next(&mut self, value: Option<Sequence>) -> Result<Stage<'a, 'd, 'g>>;

    /// Takes the error that the last expression raised. Only `try` has
    /// another answer than to pass it on.
    fn fail(&mut self, error: Error) -> Result<Stage<'a, 'd, 'g>> {
        Err(error)
    }
}
