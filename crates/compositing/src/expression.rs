//! A small, safe expression evaluator for compositing layer properties.
//!
//! Expressions are arithmetic over the property's own keyframed value (`value`) and time in
//! seconds (`time` comp time, `layerTime` layer time), with parentheses, unary signs, `+ - * / %`,
//! `^`, indexing of multi-dimensional values (`value[0]`), quoted strings for `layer()` and
//! `exposed()` references and a small set of functions. Referenced layer properties may carry
//! their own expressions, evaluated recursively with cycle and depth checks. There is no I/O,
//! state or code execution: the parser builds an expression tree and evaluates numbers only.
//! Strings as results, footage, loops, random values and the rest of EffectCraft's expression
//! language are not implemented.

use std::cell::RefCell;

use effectcraft_keyframe::Value;
use effectcraft_project::{ItemId, Layer, Project, Property};
use effectcraft_render::{EvalCtx, ExprHost};
use effectcraft_time::Tick;

/// Longest expression text accepted, in characters.
pub const MAX_EXPRESSION_CHARS: usize = 4096;

/// The expression host installed on every FilmCraft compositing render.
pub(crate) struct SimpleExpressions;

/// Deepest chain of referenced property expressions accepted before evaluation stops.
const MAX_EXPRESSION_DEPTH: usize = 32;

struct HostResolver<'a, 'b> {
    ctx: &'a EvalCtx<'b>,
    layer: &'a Layer,
    /// Properties currently being evaluated, so a reference back to one is reported as a cycle
    /// instead of recursing forever.
    stack: RefCell<Vec<(u64, u64)>>,
}

impl<'a, 'b> HostResolver<'a, 'b> {
    fn new(ctx: &'a EvalCtx<'b>, layer: &'a Layer, uid: u64) -> Self {
        Self { ctx, layer, stack: RefCell::new(vec![(layer.id.0, uid)]) }
    }

    fn property_value(&self, layer: &Layer, path: &str) -> Result<Vec<f64>, String> {
        let prop = layer
            .props
            .prop(path)
            .or_else(|| {
                let uid = path.strip_prefix('@')?.parse::<u64>().ok()?;
                layer.props.find(uid)
            })
            .ok_or_else(|| format!("no property `{path}` on layer `{}`", layer.name))?;
        self.evaluate_property(layer, prop)
    }

    /// Evaluate `prop` on `layer`, following its own enabled expression recursively; cycles back
    /// to a property already on the stack and chains deeper than the limit are errors.
    fn evaluate_property(&self, layer: &Layer, prop: &Property) -> Result<Vec<f64>, String> {
        let key = (layer.id.0, prop.uid);
        if self.stack.borrow().contains(&key) {
            return Err(format!("expression cycle through `{}` on layer `{}`", prop.name, layer.name));
        }
        if self.stack.borrow().len() >= MAX_EXPRESSION_DEPTH {
            return Err(format!("expression references are nested deeper than {MAX_EXPRESSION_DEPTH} levels"));
        }
        let layer_time = layer.layer_time(self.ctx.time);
        let base = prop.value_at(layer_time);
        let value = match prop.expr.as_ref().filter(|expr| expr.enabled) {
            Some(expr) if !expr.text.trim().is_empty() => {
                self.stack.borrow_mut().push(key);
                let result =
                    evaluate_value_with(&expr.text, self.ctx.time.seconds(), layer_time.seconds(), Some(CompMetrics::of(self.ctx.comp)), &base, Some(self));
                self.stack.borrow_mut().pop();
                result?
            }
            _ => base,
        };
        let components = value.components();
        if components.is_empty() {
            return Err(format!("property `{}` on layer `{}` is not numeric", prop.name, layer.name));
        }
        Ok(components)
    }
}

impl References for HostResolver<'_, '_> {
    fn layer_property(&self, layer_name: &str, path: &str) -> Result<Vec<f64>, String> {
        let layer = if layer_name.eq_ignore_ascii_case("thisLayer") || layer_name == self.layer.name {
            self.layer
        } else {
            self.ctx.comp.layers.iter().find(|layer| layer.name == layer_name).ok_or_else(|| format!("no layer named `{layer_name}` in this composition"))?
        };
        self.property_value(layer, path)
    }

    fn exposed(&self, name: &str) -> Result<Vec<f64>, String> {
        let controls = self.ctx.comp.essential.as_ref().ok_or_else(|| "this composition has no exposed controls".to_string())?;
        let control = controls
            .flat()
            .into_iter()
            .find(|control| control.name == name || control.id.to_string() == name)
            .ok_or_else(|| format!("no exposed control named `{name}`"))?;
        let (layer, prop) = effectcraft_project::essential::source_prop(self.ctx.project, self.ctx.comp_id, control)
            .ok_or_else(|| format!("exposed control `{name}` has no property source"))?;
        self.evaluate_property(layer, prop)
    }
}

trait References {
    fn layer_property(&self, layer: &str, path: &str) -> Result<Vec<f64>, String>;
    fn exposed(&self, name: &str) -> Result<Vec<f64>, String>;
}

#[derive(Clone, Copy)]
struct CompMetrics {
    width: f64,
    height: f64,
    duration: f64,
    frame_rate: f64,
}

impl CompMetrics {
    fn of(comp: &effectcraft_project::Comp) -> Self {
        Self {
            width: f64::from(comp.width),
            height: f64::from(comp.height),
            duration: comp.duration.seconds(),
            frame_rate: comp.frame_rate.num as f64 / comp.frame_rate.den.max(1) as f64,
        }
    }
}

impl ExprHost for SimpleExpressions {
    fn eval(&self, ctx: &EvalCtx, layer: &Layer, prop: &Property, value: &Value) -> Result<Value, String> {
        let text = prop.expr.as_ref().filter(|expr| expr.enabled).map(|expr| expr.text.as_str()).unwrap_or("");
        if text.trim().is_empty() {
            return Ok(value.clone());
        }
        let resolver = HostResolver::new(ctx, layer, prop.uid);
        evaluate_value_with(text, ctx.time.seconds(), layer.layer_time(ctx.time).seconds(), Some(CompMetrics::of(ctx.comp)), value, Some(&resolver))
    }
}

/// Validate expression syntax and length without resolving references or evaluating it.
pub fn validate_expression_syntax(text: &str) -> Result<(), String> {
    if text.chars().count() > MAX_EXPRESSION_CHARS {
        return Err(format!("expression is longer than {MAX_EXPRESSION_CHARS} characters"));
    }
    parse(text).map(|_| ())
}

/// Validate an expression against the property's base value at `time_seconds` (without a project
/// context: references to other layers, exposed controls and composition metrics are unavailable).
pub fn validate_expression(text: &str, time_seconds: f64, layer_time_seconds: f64, base: &Value) -> Result<(), String> {
    evaluate_value_with(text, time_seconds, layer_time_seconds, None, base, None).map(|_| ())
}

/// Evaluate an expression in a project's composition context (so layer/exposed/comp references
/// resolve) against the property's base value at `time`, returning the resulting property value.
pub fn evaluate_expression_for_property(project: &Project, comp_id: ItemId, layer: &Layer, prop: &Property, time: Tick, text: &str) -> Result<Value, String> {
    let comp = project.comp(comp_id).ok_or_else(|| "compositing comp is missing".to_string())?;
    let ctx = EvalCtx::new(project, comp_id, comp, time);
    let base = prop.value_at(layer.layer_time(time));
    let resolver = HostResolver::new(&ctx, layer, prop.uid);
    evaluate_value_with(text, time.seconds(), layer.layer_time(time).seconds(), Some(CompMetrics::of(comp)), &base, Some(&resolver))
}

/// Validate an expression in a project's composition context (so layer/exposed/comp references
/// resolve) against the property's base value at `time`.
pub fn validate_expression_for_property(project: &Project, comp_id: ItemId, layer: &Layer, prop: &Property, time: Tick, text: &str) -> Result<(), String> {
    evaluate_expression_for_property(project, comp_id, layer, prop, time, text).map(|_| ())
}

fn evaluate_value_with(
    text: &str,
    time_seconds: f64,
    layer_time_seconds: f64,
    comp: Option<CompMetrics>,
    base: &Value,
    references: Option<&dyn References>,
) -> Result<Value, String> {
    if text.chars().count() > MAX_EXPRESSION_CHARS {
        return Err(format!("expression is longer than {MAX_EXPRESSION_CHARS} characters"));
    }
    let components = base.components();
    let dims = base.dims();
    if dims == 0 || components.len() != dims {
        return Err(format!("expressions need a numeric property, not {}", base.kind_name()));
    }
    let expression = parse(text)?;
    let context = Context { value: &components, time: time_seconds, layer_time: layer_time_seconds, comp, references };
    let value = eval(&expression, &context)?;
    let mut result = match value {
        EvalValue::Scalar(number) => vec![number],
        EvalValue::Vector(numbers) => numbers,
        EvalValue::Text(_) => return Err("an expression result must be numeric, not text".into()),
    };
    if result.len() == 3 && dims == 4 && matches!(base, Value::Color(_)) {
        result.push(1.0);
    }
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
    Text(String),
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
        if character == '"' || character == '\'' {
            return self.string();
        }
        Err(format!("unexpected `{character}` at position {}", self.position + 1))
    }

    fn string(&mut self) -> Result<Expr, String> {
        let quote = self.peek().ok_or("missing string quote")?;
        self.position += 1;
        let mut out = String::new();
        while let Some(character) = self.peek() {
            self.position += 1;
            if character == quote {
                return Ok(Expr::Text(out));
            }
            if character == '\\' {
                let Some(escaped) = self.peek() else { return Err("unterminated escape in string".into()) };
                self.position += 1;
                out.push(match escaped {
                    'n' => '\n',
                    't' => '\t',
                    other => other,
                });
            } else {
                out.push(character);
            }
        }
        Err("unterminated string literal".into())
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
    comp: Option<CompMetrics>,
    references: Option<&'a dyn References>,
}

#[derive(Clone, Debug)]
enum EvalValue {
    Scalar(f64),
    Vector(Vec<f64>),
    Text(String),
}

impl EvalValue {
    fn components(&self) -> Vec<f64> {
        match self {
            EvalValue::Scalar(number) => vec![*number],
            EvalValue::Vector(values) => values.clone(),
            EvalValue::Text(_) => Vec::new(),
        }
    }

    fn unary(self, function: impl Fn(f64) -> f64) -> EvalValue {
        match self {
            EvalValue::Scalar(value) => EvalValue::Scalar(function(value)),
            EvalValue::Vector(values) => EvalValue::Vector(values.into_iter().map(function).collect()),
            EvalValue::Text(text) => EvalValue::Text(text),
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
            _ => Err("vector sizes do not match (or text used in arithmetic)".into()),
        }
    }
}

fn eval(expr: &Expr, context: &Context<'_>) -> Result<EvalValue, String> {
    match expr {
        Expr::Number(number) => Ok(EvalValue::Scalar(*number)),
        Expr::Text(text) => Ok(EvalValue::Text(text.clone())),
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
        "compWidth" => Ok(EvalValue::Scalar(context.comp.map_or(0.0, |c| c.width))),
        "compHeight" => Ok(EvalValue::Scalar(context.comp.map_or(0.0, |c| c.height))),
        "compDuration" => Ok(EvalValue::Scalar(context.comp.map_or(0.0, |c| c.duration))),
        "frameRate" => Ok(EvalValue::Scalar(context.comp.map_or(0.0, |c| c.frame_rate))),
        other => Err(format!("unknown variable `{other}` (use value, time, layerTime, compWidth, compHeight, compDuration, frameRate, pi or e)")),
    }
}

fn scalar_components(arguments: &[Expr], context: &Context<'_>, name: &str, count: usize) -> Result<Vec<f64>, String> {
    let values = expect_args(name, arguments, count, context)?;
    let mut out = Vec::with_capacity(count);
    for value in values {
        match value {
            EvalValue::Scalar(number) => out.push(number),
            EvalValue::Vector(_) | EvalValue::Text(_) => return Err(format!("`{name}` takes scalar components, not vectors or text")),
        }
    }
    Ok(out)
}

fn vector_math(name: &str, arguments: &[Expr], context: &Context<'_>) -> Result<EvalValue, String> {
    match name {
        "length" => {
            let value = expect_args(name, arguments, 1, context)?.into_iter().next().ok_or("missing argument")?;
            let components = value.components();
            if components.is_empty() {
                return Err("`length` needs a numeric value".into());
            }
            Ok(EvalValue::Scalar(components.iter().map(|v| v * v).sum::<f64>().sqrt()))
        }
        "dot" | "distance" => {
            let values = expect_args(name, arguments, 2, context)?;
            let mut iter = values.into_iter();
            let (Some(a), Some(b)) = (iter.next(), iter.next()) else { return Err("missing arguments".into()) };
            let (a, b) = (a.components(), b.components());
            if a.is_empty() || b.is_empty() || a.len() != b.len() {
                return Err(format!("`{name}` needs numeric vectors of the same size"));
            }
            let result =
                if name == "dot" { a.iter().zip(&b).map(|(x, y)| x * y).sum() } else { a.iter().zip(&b).map(|(x, y)| (x - y) * (x - y)).sum::<f64>().sqrt() };
            Ok(EvalValue::Scalar(result))
        }
        "normalize" => {
            let value = expect_args(name, arguments, 1, context)?.into_iter().next().ok_or("missing argument")?;
            let components = value.components();
            let length = components.iter().map(|v| v * v).sum::<f64>().sqrt();
            if !length.is_finite() || length <= 1e-12 {
                return Err("cannot normalize a zero-length vector".into());
            }
            Ok(EvalValue::Vector(components.into_iter().map(|v| v / length).collect()))
        }
        _ => Err(format!("unknown vector function `{name}`")),
    }
}

fn color_function(name: &str, arguments: &[Expr], context: &Context<'_>) -> Result<EvalValue, String> {
    match name {
        "rgb" | "rgba" => {
            let count = if name == "rgb" { 3 } else { 4 };
            let values = scalar_components(arguments, context, name, count)?;
            Ok(EvalValue::Vector(values))
        }
        "hsv" => {
            let values = scalar_components(arguments, context, name, 3)?;
            let (h, s, v) = (
                values.first().copied().unwrap_or(0.0),
                values.get(1).copied().unwrap_or(0.0).clamp(0.0, 1.0),
                values.get(2).copied().unwrap_or(0.0).clamp(0.0, 1.0),
            );
            let h = (h.rem_euclid(360.0)) / 60.0;
            let c = v * s;
            let x = c * (1.0 - (h % 2.0 - 1.0).abs());
            let (r, g, b) = match h as u32 {
                0 => (c, x, 0.0),
                1 => (x, c, 0.0),
                2 => (0.0, c, x),
                3 => (0.0, x, c),
                4 => (x, 0.0, c),
                _ => (c, 0.0, x),
            };
            let m = v - c;
            Ok(EvalValue::Vector(vec![r + m, g + m, b + m]))
        }
        _ => Err(format!("unknown color function `{name}`")),
    }
}

fn text_argument(arguments: &[Expr], position: usize, context: &Context<'_>, name: &str) -> Result<String, String> {
    let expression = arguments.get(position).ok_or_else(|| format!("`{name}` is missing argument {}", position + 1))?;
    match eval(expression, context)? {
        EvalValue::Text(text) => Ok(text),
        _ => Err(format!("`{name}` argument {} must be a quoted string", position + 1)),
    }
}

fn reference_value(components: Vec<f64>) -> EvalValue {
    if components.len() == 1 { EvalValue::Scalar(components.first().copied().unwrap_or(0.0)) } else { EvalValue::Vector(components) }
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
        "lerp" | "mix" => lerp_values(arguments, context),
        "length" | "dot" | "distance" | "normalize" => vector_math(&lower, arguments, context),
        "rgb" | "rgba" | "hsv" => color_function(&lower, arguments, context),
        "vec" | "point" => {
            if !(2..=4).contains(&arguments.len()) {
                return Err(format!("`{lower}` takes 2 to 4 components, not {}", arguments.len()));
            }
            let mut components = Vec::with_capacity(arguments.len());
            for argument in arguments {
                match eval(argument, context)? {
                    EvalValue::Scalar(value) => components.push(value),
                    EvalValue::Vector(_) | EvalValue::Text(_) => return Err(format!("`{lower}` takes scalar components")),
                }
            }
            Ok(EvalValue::Vector(components))
        }
        "vec2" | "vec3" | "vec4" => {
            let count = lower.as_bytes().get(3).map_or(2, |digit| usize::from(digit.saturating_sub(b'0')));
            Ok(EvalValue::Vector(scalar_components(arguments, context, &lower, count)?))
        }
        "layer" | "layerproperty" => {
            if arguments.len() != 2 {
                return Err(format!("`{lower}` takes a layer name and a property path/uid"));
            }
            let name = text_argument(arguments, 0, context, &lower)?;
            let path = text_argument(arguments, 1, context, &lower)?;
            let references = context.references.ok_or_else(|| "layer references are not available in this context".to_string())?;
            Ok(reference_value(references.layer_property(&name, &path)?))
        }
        "exposed" | "control" => {
            if arguments.len() != 1 {
                return Err(format!("`{lower}` takes an exposed control name or id"));
            }
            let name = text_argument(arguments, 0, context, &lower)?;
            let references = context.references.ok_or_else(|| "exposed controls are not available in this context".to_string())?;
            Ok(reference_value(references.exposed(&name)?))
        }
        other => Err(format!(
            "unknown function `{other}` (use abs, sin, cos, tan, sqrt, floor, ceil, round, sign, exp, ln, min, max, pow, atan2, clamp, lerp/mix, vec, vec2, vec3, vec4, point, length, dot, distance, normalize, rgb, rgba, hsv, layer or exposed)"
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

/// A canned expression offered by the editor's Preset picker and discoverable through the
/// `compositing.expression.presets` command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExpressionPreset {
    /// Stable preset id (also the picker option key).
    pub id: &'static str,
    /// English label key, translated by the user interface.
    pub label: &'static str,
    /// Expression text written to the property.
    pub expression: &'static str,
    /// Whether the preset only applies to color properties.
    pub color_only: bool,
}

/// Presets offered for layer-property expression fields; all are validated like typed expressions
/// before being stored.
pub const EXPRESSION_PRESETS: &[ExpressionPreset] = &[
    ExpressionPreset { id: "oscillate", label: "Oscillate", expression: "value + sin(time * 2) * 10", color_only: false },
    ExpressionPreset { id: "fade_in", label: "Fade In", expression: "value * clamp(time, 0, 1)", color_only: false },
    ExpressionPreset { id: "fade_out", label: "Fade Out", expression: "value * clamp(compDuration - time, 0, 1)", color_only: false },
    ExpressionPreset { id: "pulse", label: "Pulse", expression: "value * (0.5 + 0.5 * sin(time * 6))", color_only: false },
    ExpressionPreset { id: "ramp", label: "Time ramp", expression: "value + time * 10", color_only: false },
    ExpressionPreset { id: "hue_cycle", label: "Hue cycle", expression: "hsv(time * 60, 1, 1)", color_only: true },
];

/// The expression for a preset id, filtered by whether the property is a color property.
pub fn preset_expression(id: &str, is_color: bool) -> Option<&'static str> {
    EXPRESSION_PRESETS.iter().find(|preset| preset.id == id && (!preset.color_only || is_color)).map(|preset| preset.expression)
}

/// One candidate offered by [`complete_expression`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExpressionCompletion {
    /// Text shown in the completion list.
    pub label: String,
    /// Text that replaces the completed prefix.
    pub insert: String,
    /// Function candidates insert an opening parenthesis.
    pub is_function: bool,
}

const EXPRESSION_VARIABLES: &[&str] = &["value", "time", "layerTime", "compWidth", "compHeight", "compDuration", "frameRate", "pi", "e"];

const EXPRESSION_FUNCTIONS: &[&str] = &[
    "abs",
    "sin",
    "cos",
    "tan",
    "sqrt",
    "floor",
    "ceil",
    "round",
    "sign",
    "exp",
    "ln",
    "min",
    "max",
    "pow",
    "atan2",
    "clamp",
    "lerp",
    "mix",
    "length",
    "dot",
    "distance",
    "normalize",
    "rgb",
    "rgba",
    "hsv",
    "vec",
    "vec2",
    "vec3",
    "vec4",
    "point",
    "layer",
    "layerProperty",
    "exposed",
    "control",
];

const COMMON_LAYER_PATHS: &[&str] = &[
    "transform/opacity",
    "transform/position",
    "transform/scale",
    "transform/rotation",
    "transform/anchorPoint",
    "transform/orientation",
    "transform/xRotation",
    "transform/yRotation",
    "transform/zRotation",
];

/// Completion candidates for an expression at `caret` (a byte offset into `text`), with the byte
/// range they replace. Identifier prefixes complete variables, constants and functions (functions
/// insert `(`); inside `layer("…", "…")` and `exposed("…")` strings, matching layer names, property
/// paths and exposed control names are offered from the supplied composition context.
pub fn complete_expression(
    text: &str,
    caret: usize,
    layers: &[String],
    exposed: &[String],
    paths: &[String],
) -> Option<(std::ops::Range<usize>, Vec<ExpressionCompletion>)> {
    let before = text.get(..caret)?;
    let mut out = Vec::new();
    if let Some((quote_start, quote)) = open_string_at(before) {
        let (call, argument) = call_context_before(&text[..quote_start])?;
        let call = call.to_ascii_lowercase();
        let content_start = quote_start + quote.len_utf8();
        let prefix = text.get(content_start..caret)?;
        if matches!(call.as_str(), "layer" | "layerproperty") && argument == 0 {
            let mut seen = std::collections::HashSet::new();
            for name in std::iter::once("thisLayer".to_string()).chain(layers.iter().cloned()) {
                if seen.insert(name.clone()) && name.to_ascii_lowercase().starts_with(&prefix.to_ascii_lowercase()) {
                    out.push(ExpressionCompletion { label: name.clone(), insert: escape_for_quote(&name, quote), is_function: false });
                }
            }
            return (!out.is_empty()).then_some((content_start..caret, out));
        }
        if matches!(call.as_str(), "layer" | "layerproperty") && argument == 1 {
            let mut seen = std::collections::HashSet::new();
            let candidates = COMMON_LAYER_PATHS.iter().copied().map(str::to_owned).chain(paths.iter().cloned());
            for path in candidates {
                if seen.insert(path.clone()) && path.to_ascii_lowercase().starts_with(&prefix.to_ascii_lowercase()) {
                    out.push(ExpressionCompletion { label: path.clone(), insert: escape_for_quote(&path, quote), is_function: false });
                }
            }
            return (!out.is_empty()).then_some((content_start..caret, out));
        }
        if matches!(call.as_str(), "exposed" | "control") && argument == 0 {
            let mut seen = std::collections::HashSet::new();
            for name in exposed {
                if seen.insert(name.clone()) && name.to_ascii_lowercase().starts_with(&prefix.to_ascii_lowercase()) {
                    out.push(ExpressionCompletion { label: name.clone(), insert: escape_for_quote(name, quote), is_function: false });
                }
            }
            return (!out.is_empty()).then_some((content_start..caret, out));
        }
        return None;
    }
    let start = identifier_start(before);
    let prefix = text.get(start..caret)?;
    if prefix.is_empty() {
        return None;
    }
    let lower = prefix.to_ascii_lowercase();
    for name in EXPRESSION_VARIABLES {
        if name.to_ascii_lowercase().starts_with(&lower) {
            out.push(ExpressionCompletion { label: (*name).to_string(), insert: (*name).to_string(), is_function: false });
        }
    }
    for name in EXPRESSION_FUNCTIONS {
        if name.to_ascii_lowercase().starts_with(&lower) {
            out.push(ExpressionCompletion { label: (*name).to_string(), insert: format!("{name}("), is_function: true });
        }
    }
    (!out.is_empty()).then_some((start..caret, out))
}

fn identifier_start(before: &str) -> usize {
    let mut start = before.len();
    while start > 0 {
        let Some(ch) = before.get(..start).and_then(|part| part.chars().next_back()) else { break };
        if ch.is_alphanumeric() || ch == '_' {
            start -= ch.len_utf8();
        } else {
            break;
        }
    }
    start
}

fn open_string_at(before: &str) -> Option<(usize, char)> {
    let mut quote = None;
    let mut escaped = false;
    for (index, ch) in before.char_indices() {
        if let Some((_, open)) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == open {
                quote = None;
            }
        } else if ch == '"' || ch == '\'' {
            quote = Some((index, ch));
            escaped = false;
        }
    }
    quote
}

fn call_context_before(prefix: &str) -> Option<(String, usize)> {
    let mut stack: Vec<(String, usize)> = Vec::new();
    let mut chars = prefix.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        if ch == '"' || ch == '\'' {
            let closed = ch;
            let mut escaped = false;
            for (_, inner) in chars.by_ref() {
                if escaped {
                    escaped = false;
                } else if inner == '\\' {
                    escaped = true;
                } else if inner == closed {
                    break;
                }
            }
            continue;
        }
        match ch {
            '(' => {
                let name: String =
                    prefix[..index].trim_end().chars().rev().take_while(|c| c.is_alphanumeric() || *c == '_').collect::<String>().chars().rev().collect();
                stack.push((name, 0));
            }
            ',' => {
                if let Some(top) = stack.last_mut() {
                    top.1 += 1;
                }
            }
            ')' => {
                stack.pop();
            }
            _ => {}
        }
    }
    stack.pop()
}

fn escape_for_quote(value: &str, quote: char) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        if ch == '\\' || ch == quote {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}
