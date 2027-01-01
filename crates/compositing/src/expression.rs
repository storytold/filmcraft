//! A small, safe expression evaluator for compositing layer properties.
//!
//! Expressions are arithmetic over the property's own keyframed value (`value`) and time in
//! seconds (`time` comp time, `layerTime` layer time), with parentheses, unary signs, `+ - * / %`,
//! `^`, indexing of multi-dimensional values (`value[0]`) and a small set of functions. There is
//! no I/O, state or code execution: the parser builds an expression tree and evaluates numbers
//! only. [After Effects' full language](https://helpx.adobe.com/after-effects/using/expression-language-reference.html)
//! is not implemented (no strings, layers, footage, loops or random state).

use effectcraft_keyframe::Value;
use effectcraft_project::{Layer, Property};
use effectcraft_render::{EvalCtx, ExprHost};

/// Longest expression text accepted, in characters.
pub const MAX_EXPRESSION_CHARS: usize = 4096;

/// The expression host installed on every FilmCraft compositing render.
pub(crate) struct SimpleExpressions;

impl ExprHost for SimpleExpressions {
    fn eval(&self, ctx: &EvalCtx, layer: &Layer, prop: &Property, value: &Value) -> Result<Value, String> {
        let text = prop.expr.as_ref().filter(|expr| expr.enabled).map(|expr| expr.text.as_str()).unwrap_or("");
        if text.trim().is_empty() {
            return Ok(value.clone());
        }
        evaluate_value(text, ctx.time.seconds(), layer.layer_time(ctx.time).seconds(), value)
    }
}

/// Validate an expression against the property's base value at `time_seconds`.
pub fn validate_expression(text: &str, time_seconds: f64, layer_time_seconds: f64, base: &Value) -> Result<(), String> {
    evaluate_value(text, time_seconds, layer_time_seconds, base).map(|_| ())
}

fn evaluate_value(text: &str, time_seconds: f64, layer_time_seconds: f64, base: &Value) -> Result<Value, String> {
    if text.chars().count() > MAX_EXPRESSION_CHARS {
        return Err(format!("expression is longer than {MAX_EXPRESSION_CHARS} characters"));
    }
    let components = base.components();
    let dims = base.dims();
    if dims == 0 || components.len() != dims {
        return Err(format!("expressions need a numeric property, not {}", base.kind_name()));
    }
    let expression = parse(text)?;
    let context = Context { value: &components, time: time_seconds, layer_time: layer_time_seconds };
    let value = eval(&expression, &context)?;
    let result = match value {
        EvalValue::Scalar(number) => vec![number],
        EvalValue::Vector(numbers) => numbers,
    };
    if result.len() != dims {
        return Err(format!("expression returns {} value(s) for a {dims}-dimensional property", result.len()));
    }
    if result.iter().any(|number| !number.is_finite()) {
        return Err("expression result is not finite".into());
    }
    Ok(base.with_components(&result))
}

#[derive(Clone, Debug)]
enum Expr {
    Number(f64),
    Variable(String),
    Negate(Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    Call(String, Vec<Expr>),
    Index(Box<Expr>, Box<Expr>),
}

#[derive(Clone, Copy, Debug)]
enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Pow,
}

struct Parser {
    characters: Vec<char>,
    position: usize,
}

fn parse(text: &str) -> Result<Expr, String> {
    let mut parser = Parser { characters: text.chars().collect(), position: 0 };
    parser.skip_space();
    if parser.at_end() {
        return Err("empty expression".into());
    }
    let expr = parser.expression()?;
    parser.skip_space();
    if !parser.at_end() {
        return Err(format!("unexpected `{}` at position {}", parser.peek().unwrap_or(' '), parser.position + 1));
    }
    Ok(expr)
}

impl Parser {
    fn at_end(&self) -> bool {
        self.position >= self.characters.len()
    }

    fn peek(&self) -> Option<char> {
        self.characters.get(self.position).copied()
    }

    fn skip_space(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.position += 1;
        }
    }

    fn consume(&mut self, expected: char) -> bool {
        if self.peek() == Some(expected) {
            self.position += 1;
            true
        } else {
            false
        }
    }

    fn expression(&mut self) -> Result<Expr, String> {
        let mut left = self.term()?;
        loop {
            self.skip_space();
            let op = match self.peek() {
                Some('+') => BinOp::Add,
                Some('-') => BinOp::Sub,
                _ => return Ok(left),
            };
            self.position += 1;
            let right = self.term()?;
            left = Expr::Binary(op, Box::new(left), Box::new(right));
        }
    }

    fn term(&mut self) -> Result<Expr, String> {
        let mut left = self.power()?;
        loop {
            self.skip_space();
            let op = match self.peek() {
                Some('*') => BinOp::Mul,
                Some('/') => BinOp::Div,
                Some('%') => BinOp::Rem,
                _ => return Ok(left),
            };
            self.position += 1;
            let right = self.power()?;
            left = Expr::Binary(op, Box::new(left), Box::new(right));
        }
    }

    fn power(&mut self) -> Result<Expr, String> {
        let base = self.unary()?;
        self.skip_space();
        if self.consume('^') {
            let exponent = self.power()?;
            return Ok(Expr::Binary(BinOp::Pow, Box::new(base), Box::new(exponent)));
        }
        Ok(base)
    }

    fn unary(&mut self) -> Result<Expr, String> {
        self.skip_space();
        if self.consume('-') {
            return Ok(Expr::Negate(Box::new(self.unary()?)));
        }
        if self.consume('+') {
            return self.unary();
        }
        self.postfix()
    }

    fn postfix(&mut self) -> Result<Expr, String> {
        let mut expr = self.primary()?;
        loop {
            self.skip_space();
            if self.consume('[') {
                let index = self.expression()?;
                self.skip_space();
                if !self.consume(']') {
                    return Err(format!("expected `]` at position {}", self.position + 1));
                }
                expr = Expr::Index(Box::new(expr), Box::new(index));
            } else {
                return Ok(expr);
            }
        }
    }

    fn primary(&mut self) -> Result<Expr, String> {
        self.skip_space();
        let Some(character) = self.peek() else { return Err(format!("expected a value at position {}", self.position + 1)) };
        if character == '(' {
            self.position += 1;
            let expr = self.expression()?;
            self.skip_space();
            if !self.consume(')') {
                return Err(format!("expected `)` at position {}", self.position + 1));
            }
            return Ok(expr);
        }
        if character.is_ascii_digit() || character == '.' {
            return self.number();
        }
        if character.is_alphabetic() || character == '_' {
            return self.identifier();
        }
        Err(format!("unexpected `{character}` at position {}", self.position + 1))
    }

    fn number(&mut self) -> Result<Expr, String> {
        let start = self.position;
        while self.peek().is_some_and(|c| c.is_ascii_digit() || c == '.') {
            self.position += 1;
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            let before = self.position;
            self.position += 1;
            if matches!(self.peek(), Some('+' | '-')) {
                self.position += 1;
            }
            let digits = self.position;
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.position += 1;
            }
            if digits == self.position {
                self.position = before;
            }
        }
        let text: String = self.characters.get(start..self.position).unwrap_or_default().iter().collect();
        let number = text.parse::<f64>().map_err(|_| format!("invalid number `{text}` at position {}", start + 1))?;
        if !number.is_finite() {
            return Err(format!("number `{text}` is not finite"));
        }
        Ok(Expr::Number(number))
    }

    fn identifier(&mut self) -> Result<Expr, String> {
        let start = self.position;
        while self.peek().is_some_and(|c| c.is_alphanumeric() || c == '_') {
            self.position += 1;
        }
        let name: String = self.characters.get(start..self.position).unwrap_or_default().iter().collect();
        self.skip_space();
        if !self.consume('(') {
            return Ok(Expr::Variable(name));
        }
        let mut args = Vec::new();
        self.skip_space();
        if self.consume(')') {
            return Ok(Expr::Call(name, args));
        }
        loop {
            args.push(self.expression()?);
            self.skip_space();
            if self.consume(',') {
                continue;
            }
            if self.consume(')') {
                return Ok(Expr::Call(name, args));
            }
            return Err(format!("expected `,` or `)` in call to `{name}` at position {}", self.position + 1));
        }
    }
}

struct Context<'a> {
    value: &'a [f64],
    time: f64,
    layer_time: f64,
}

#[derive(Clone, Debug)]
enum EvalValue {
    Scalar(f64),
    Vector(Vec<f64>),
}

impl EvalValue {
    fn components(&self) -> Vec<f64> {
        match self {
            EvalValue::Scalar(number) => vec![*number],
            EvalValue::Vector(values) => values.clone(),
        }
    }

    fn unary(self, function: impl Fn(f64) -> f64) -> EvalValue {
        match self {
            EvalValue::Scalar(value) => EvalValue::Scalar(function(value)),
            EvalValue::Vector(values) => EvalValue::Vector(values.into_iter().map(function).collect()),
        }
    }

    fn binary(self, other: EvalValue, function: impl Fn(f64, f64) -> f64) -> Result<EvalValue, String> {
        match (self, other) {
            (EvalValue::Scalar(a), EvalValue::Scalar(b)) => Ok(EvalValue::Scalar(function(a, b))),
            (EvalValue::Vector(a), EvalValue::Vector(b)) if a.len() == b.len() => {
                Ok(EvalValue::Vector(a.into_iter().zip(b).map(|(x, y)| function(x, y)).collect()))
            }
            (EvalValue::Vector(a), EvalValue::Scalar(b)) => Ok(EvalValue::Vector(a.into_iter().map(|x| function(x, b)).collect())),
            (EvalValue::Scalar(a), EvalValue::Vector(b)) => Ok(EvalValue::Vector(b.into_iter().map(|y| function(a, y)).collect())),
            _ => Err("vector sizes do not match".into()),
        }
    }
}

fn eval(expr: &Expr, context: &Context<'_>) -> Result<EvalValue, String> {
    match expr {
        Expr::Number(number) => Ok(EvalValue::Scalar(*number)),
        Expr::Variable(name) => variable(name, context),
        Expr::Negate(inner) => Ok(eval(inner, context)?.unary(|value| -value)),
        Expr::Binary(op, left, right) => {
            let (left, right) = (eval(left, context)?, eval(right, context)?);
            let operation: fn(f64, f64) -> f64 = match op {
                BinOp::Add => |a: f64, b: f64| a + b,
                BinOp::Sub => |a: f64, b: f64| a - b,
                BinOp::Mul => |a: f64, b: f64| a * b,
                BinOp::Div => |a: f64, b: f64| a / b,
                BinOp::Rem => |a: f64, b: f64| a % b,
                BinOp::Pow => |a: f64, b: f64| a.powf(b),
            };
            left.binary(right, operation)
        }
        Expr::Call(name, arguments) => call(name, arguments, context),
        Expr::Index(base, index) => {
            let EvalValue::Vector(values) = eval(base, context)? else { return Err("indexing needs a multi-dimensional value".into()) };
            let EvalValue::Scalar(index) = eval(index, context)? else { return Err("an index must be a single number".into()) };
            if !index.is_finite() || index.fract() != 0.0 || index < 0.0 || index as usize >= values.len() {
                return Err(format!("index {index} is outside 0..{}", values.len()));
            }
            Ok(EvalValue::Scalar(values[index as usize]))
        }
    }
}

fn variable(name: &str, context: &Context<'_>) -> Result<EvalValue, String> {
    match name {
        "value" => Ok(if context.value.len() == 1 {
            EvalValue::Scalar(context.value.first().copied().unwrap_or(0.0))
        } else {
            EvalValue::Vector(context.value.to_vec())
        }),
        "time" => Ok(EvalValue::Scalar(context.time)),
        "layerTime" => Ok(EvalValue::Scalar(context.layer_time)),
        "pi" => Ok(EvalValue::Scalar(std::f64::consts::PI)),
        "e" => Ok(EvalValue::Scalar(std::f64::consts::E)),
        other => Err(format!("unknown variable `{other}` (use value, time, layerTime, pi or e)")),
    }
}

fn expect_args(name: &str, arguments: &[Expr], count: usize, context: &Context<'_>) -> Result<Vec<EvalValue>, String> {
    if arguments.len() != count {
        return Err(format!("`{name}` takes {count} argument(s), not {}", arguments.len()));
    }
    arguments.iter().map(|argument| eval(argument, context)).collect()
}

fn call(name: &str, arguments: &[Expr], context: &Context<'_>) -> Result<EvalValue, String> {
    let lower = name.to_ascii_lowercase();
    match lower.as_str() {
        "abs" | "sin" | "cos" | "tan" | "sqrt" | "floor" | "ceil" | "round" | "sign" | "exp" | "ln" => {
            let value = expect_args(&lower, arguments, 1, context)?.into_iter().next().ok_or("missing argument")?;
            let function: fn(f64) -> f64 = match lower.as_str() {
                "abs" => |v: f64| v.abs(),
                "sin" => |v: f64| v.sin(),
                "cos" => |v: f64| v.cos(),
                "tan" => |v: f64| v.tan(),
                "sqrt" => |v: f64| v.sqrt(),
                "floor" => |v: f64| v.floor(),
                "ceil" => |v: f64| v.ceil(),
                "round" => |v: f64| v.round(),
                "sign" => |v: f64| {
                    if v > 0.0 {
                        1.0
                    } else if v < 0.0 {
                        -1.0
                    } else {
                        0.0
                    }
                },
                "exp" => |v: f64| v.exp(),
                _ => |v: f64| v.ln(),
            };
            Ok(value.unary(function))
        }
        "min" | "max" | "pow" | "atan2" => {
            let values = expect_args(&lower, arguments, 2, context)?;
            let mut iter = values.into_iter();
            let (Some(first), Some(second)) = (iter.next(), iter.next()) else { return Err("missing arguments".into()) };
            let function: fn(f64, f64) -> f64 = match lower.as_str() {
                "min" => |a: f64, b: f64| a.min(b),
                "max" => |a: f64, b: f64| a.max(b),
                "pow" => |a: f64, b: f64| a.powf(b),
                _ => |a: f64, b: f64| a.atan2(b),
            };
            first.binary(second, function)
        }
        "clamp" => {
            let values = expect_args("clamp", arguments, 3, context)?;
            let mut iter = values.into_iter();
            let (Some(value), Some(minimum), Some(maximum)) = (iter.next(), iter.next(), iter.next()) else {
                return Err("missing arguments".into());
            };
            let clamped = value.binary(minimum, |v, low| v.max(low))?;
            clamped.binary(maximum, |v, high| v.min(high))
        }
        "lerp" => lerp_values(arguments, context),
        "vec" | "point" => {
            if !(2..=4).contains(&arguments.len()) {
                return Err(format!("`{lower}` takes 2 to 4 components, not {}", arguments.len()));
            }
            let mut components = Vec::with_capacity(arguments.len());
            for argument in arguments {
                match eval(argument, context)? {
                    EvalValue::Scalar(value) => components.push(value),
                    EvalValue::Vector(_) => return Err(format!("`{lower}` takes scalar components")),
                }
            }
            Ok(EvalValue::Vector(components))
        }
        other => Err(format!(
            "unknown function `{other}` (use abs, sin, cos, tan, sqrt, floor, ceil, round, sign, exp, ln, min, max, pow, atan2, clamp, lerp or vec)"
        )),
    }
}

// The lerp helper is kept separate so the function dispatch stays readable and avoids
// evaluating its arguments twice.
fn lerp_values(arguments: &[Expr], context: &Context<'_>) -> Result<EvalValue, String> {
    let values = expect_args("lerp", arguments, 3, context)?;
    let mut iter = values.into_iter();
    let (Some(a), Some(b), Some(t)) = (iter.next(), iter.next(), iter.next()) else { return Err("missing arguments".into()) };
    let a = a.components();
    let b = b.components();
    let t = t.components();
    if a.len() != b.len() && a.len() != 1 && b.len() != 1 {
        return Err("vector sizes do not match".into());
    }
    let len = a.len().max(b.len()).max(t.len());
    if (a.len() != 1 && a.len() != len) || (b.len() != 1 && b.len() != len) || (t.len() != 1 && t.len() != len) {
        return Err("vector sizes do not match".into());
    }
    let mut out = Vec::with_capacity(len);
    for index in 0..len {
        let av = a.get(index.min(a.len().saturating_sub(1))).copied().unwrap_or(0.0);
        let bv = b.get(index.min(b.len().saturating_sub(1))).copied().unwrap_or(0.0);
        let tv = t.get(index.min(t.len().saturating_sub(1))).copied().unwrap_or(0.0);
        out.push(av + (bv - av) * tv);
    }
    Ok(if out.len() == 1 { EvalValue::Scalar(out.first().copied().unwrap_or(0.0)) } else { EvalValue::Vector(out) })
}
