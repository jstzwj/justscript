//! Expression AST nodes.

use crate::ast::lit::Lit;
use crate::ast::op::{AssignOp, BinOp, UnaryOp, UpdateOp};
use crate::ast::pat::PropKey;
use crate::{Span, Utf16String};

/// A boxed expression, used pervasively to break recursive type sizes.
pub type BoxExpr = Box<Expr>;

/// Which phase a static or dynamic module request targets.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug, Default)]
pub enum ImportPhase {
    /// An ordinary static import or `import(...)`.
    #[default]
    Eval,
    /// `import.source(...)`.
    Source,
    /// `import.defer(...)`.
    Defer,
}

/// An ECMAScript expression.
#[derive(Clone, Debug)]
pub enum Expr {
    /// `this`
    This(Span),
    /// A super reference (`super`, `super.x`, `super(...)`).
    Super(Span),
    /// The `new.target` meta-property.
    NewTarget(Span),
    /// An identifier reference, e.g. `foo`.
    Ident { span: Span, name: String },
    /// A literal.
    Lit(Lit),
    /// A template literal with interpolation.
    TemplateLit {
        span: Span,
        quasis: Vec<(Option<Utf16String>, Utf16String)>,
        expressions: Vec<Expr>,
    },
    /// An array literal `[a, b, ...c]`.
    Array {
        span: Span,
        elements: Vec<Option<ArrayExprElement>>,
        /// Runtime-neutral for an array literal, but significant when cover
        /// grammar reinterprets `[...x,]` as an AssignmentPattern.
        trailing_comma: bool,
    },
    /// An object literal `{ a, b: c, ...d }`.
    Object { span: Span, props: Vec<ObjectProp> },
    /// A function expression.
    Function(Box<FunctionExpr>),
    /// An arrow function.
    Arrow(Box<ArrowExpr>),
    /// A class expression.
    Class(Box<ClassExpr>),
    /// A regular expression literal.
    Regex {
        span: Span,
        pattern: Utf16String,
        flags: String,
    },
    /// A parenthesized expression (transparent; kept for spans).
    Paren { span: Span, expr: BoxExpr },
    /// Unary prefix `-x`, `!x`, `typeof x`, ...
    Unary {
        span: Span,
        op: UnaryOp,
        arg: BoxExpr,
    },
    /// `++x` / `--x` (prefix) and `x++` / `x--` (postfix).
    Update {
        span: Span,
        op: UpdateOp,
        prefix: bool,
        arg: BoxExpr,
    },
    /// A binary operation `a + b`.
    Binary {
        span: Span,
        op: BinOp,
        left: BoxExpr,
        right: BoxExpr,
    },
    /// A private brand check, `#name in object`. This is a dedicated grammar
    /// production: a PrivateIdentifier is not otherwise an expression.
    PrivateIn {
        span: Span,
        name: String,
        right: BoxExpr,
    },
    /// A logical short-circuit chain, used for `a && b && c`.
    Logical {
        span: Span,
        op: BinOp,
        left: BoxExpr,
        right: BoxExpr,
    },
    /// A conditional / ternary `c ? a : b`.
    Conditional {
        span: Span,
        test: BoxExpr,
        cons: BoxExpr,
        alt: BoxExpr,
    },
    /// An assignment `lhs op rhs`.
    Assign {
        span: Span,
        op: AssignOp,
        left: AssignTarget,
        right: BoxExpr,
    },
    /// A sequence `a, b, c`.
    Sequence { span: Span, exprs: Vec<Expr> },
    /// A member access `obj.prop` or `obj[expr]`.
    Member(Box<MemberExpr>),
    /// A call `callee(args)`.
    Call(Box<CallExpr>),
    /// `new C(args)`.
    New(Box<NewExpr>),
    /// Tagged template `tag\`...\``.
    TaggedTemplate {
        span: Span,
        tag: BoxExpr,
        template: Box<Expr>,
    },
    /// Spread / rest in an argument or array position: `...x`.
    Spread { span: Span, arg: BoxExpr },
    /// `yield expr` / `yield* expr`.
    Yield {
        span: Span,
        arg: Option<BoxExpr>,
        delegate: bool,
    },
    /// `await expr`.
    Await { span: Span, arg: BoxExpr },
    /// Dynamic import call `import(source)` / `import(source, options)`,
    /// and the source/defer phase forms `import.source(...)` /
    /// `import.defer(...)`. Parsed, not executed (no module linker).
    ImportCall {
        span: Span,
        phase: ImportPhase,
        source: BoxExpr,
        options: Option<BoxExpr>,
    },
    /// `import.meta` — the module metadata object. Parsed, not executed.
    ImportMeta(Span),
}

impl Expr {
    /// The byte span this expression covers in the source.
    pub fn span(&self) -> Span {
        match self {
            Expr::This(s) | Expr::Super(s) | Expr::NewTarget(s) => *s,
            Expr::Lit(l) => l.span(),
            Expr::Ident { span, .. }
            | Expr::TemplateLit { span, .. }
            | Expr::Array { span, .. }
            | Expr::Object { span, .. }
            | Expr::Regex { span, .. }
            | Expr::Paren { span, .. }
            | Expr::Unary { span, .. }
            | Expr::Update { span, .. }
            | Expr::Binary { span, .. }
            | Expr::PrivateIn { span, .. }
            | Expr::Logical { span, .. }
            | Expr::Conditional { span, .. }
            | Expr::Assign { span, .. }
            | Expr::Sequence { span, .. }
            | Expr::TaggedTemplate { span, .. }
            | Expr::Spread { span, .. }
            | Expr::Yield { span, .. }
            | Expr::Await { span, .. }
            | Expr::ImportCall { span, .. }
            | Expr::ImportMeta(span) => *span,
            Expr::Function(f) => f.span,
            Expr::Arrow(a) => a.span,
            Expr::Class(c) => c.span,
            Expr::Member(m) => m.span,
            Expr::Call(c) => c.span,
            Expr::New(n) => n.span,
        }
    }
}

#[derive(Clone, Debug)]
pub enum ArrayExprElement {
    Expr(Expr),
    Spread(Expr),
}

/// The left-hand side of an assignment (after destructuring analysis).
#[derive(Clone, Debug)]
pub enum AssignTarget {
    Ident {
        span: Span,
        name: String,
        /// `true` when the identifier was parenthesized at the assignment
        /// target (`(x) = …`). ECMA-262's IsIdentifierRef is false for such a
        /// target, so NamedEvaluation/SetFunctionName must not apply.
        parenthesized: bool,
    },
    Member(Box<MemberExpr>),
    /// A destructuring pattern — resolved to a [`crate::ast::pat::Pat`] by the parser.
    Pat(crate::ast::pat::Pat),
    /// A `CallExpression` target (`f() = 1`): Annex B web-compat semantics —
    /// legal syntax in sloppy code, but the assignment evaluates the call (for
    /// its side effects) and then throws a `ReferenceError` at runtime. Strict
    /// code rejects the form at parse time.
    Call(BoxExpr),
}

#[derive(Clone, Debug)]
pub struct MemberExpr {
    pub span: Span,
    pub object: BoxExpr,
    pub property: MemberProp,
    /// `true` for an optional access `obj?.prop` / `obj?.[expr]`.
    pub optional: bool,
}

#[derive(Clone, Debug)]
pub enum MemberProp {
    /// `obj.name`
    Ident(String),
    /// `obj.#name`
    Private(String),
    /// `obj[expr]`
    Computed(BoxExpr),
}

#[derive(Clone, Debug)]
pub struct CallExpr {
    pub span: Span,
    pub callee: BoxExpr,
    pub args: Vec<CallArg>,
    /// `true` for optional calls `callee?.(...)`.
    pub optional: bool,
}

#[derive(Clone, Debug)]
pub enum CallArg {
    Expr(Expr),
    Spread(Expr),
}

#[derive(Clone, Debug)]
pub struct NewExpr {
    pub span: Span,
    pub callee: BoxExpr,
    pub args: Vec<CallArg>,
}

#[derive(Clone, Debug)]
pub struct ObjectProp {
    pub span: Span,
    pub key: PropKey,
    pub value: ObjectPropValue,
    pub computed: bool,
    pub method: bool,
    pub shorthand: bool,
    /// `get` / `set` accessor, if any.
    pub kind: ObjectPropKind,
}

#[derive(Clone, Debug)]
pub enum ObjectPropValue {
    Expr(Expr),
    /// `get prop() {}` / `set prop(v) {}`.
    Method(Box<FunctionExpr>),
    Spread(Expr),
}

#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub enum ObjectPropKind {
    #[default]
    Init,
    Get,
    Set,
}

/// A function (declaration or expression) body.
#[derive(Clone, Debug)]
pub struct Function {
    pub span: Span,
    pub name: Option<String>,
    pub params: Vec<crate::ast::pat::Pat>,
    pub body: Vec<crate::ast::stmt::Stmt>,
    pub is_async: bool,
    pub is_generator: bool,
}

pub type FunctionExpr = Function;
pub type FunctionDecl = Function;

/// An arrow function. The body is either a block or a single expression
/// (implicit-return shorthand).
#[derive(Clone, Debug)]
pub struct ArrowExpr {
    pub span: Span,
    pub params: Vec<crate::ast::pat::Pat>,
    pub body: ArrowBody,
    pub is_async: bool,
}

#[derive(Clone, Debug)]
pub enum ArrowBody {
    Block(Vec<crate::ast::stmt::Stmt>),
    Expr(BoxExpr),
}

/// A class expression / declaration.
#[derive(Clone, Debug)]
pub struct Class {
    pub span: Span,
    pub name: Option<String>,
    pub superclass: Option<BoxExpr>,
    pub body: Vec<ClassMember>,
    /// Class-level decorators (`@dec class C {}`). Stage-3 proposal; parsed,
    /// not executed.
    pub decorators: Vec<crate::ast::expr::Expr>,
}

pub type ClassExpr = Class;
pub type ClassDecl = Class;

#[derive(Clone, Debug)]
pub struct ClassMember {
    pub span: Span,
    pub key: PropKey,
    pub value: ClassMemberValue,
    pub static_: bool,
    pub computed: bool,
    pub kind: ClassMemberKind,
    /// Element-level decorators (`@dec method() {}`). Stage-3 proposal; parsed,
    /// not executed.
    pub decorators: Vec<crate::ast::expr::Expr>,
}

#[derive(Clone, Debug)]
pub enum ClassMemberValue {
    Method(Box<FunctionExpr>),
    Field(Option<Expr>),
    /// `static { ... }` — a class static initializer block (executes at class
    /// creation; parsed but not yet executed by the VM).
    StaticBlock(Vec<crate::ast::stmt::Stmt>),
}

#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub enum ClassMemberKind {
    #[default]
    Method,
    Constructor,
    Get,
    Set,
    Field,
    StaticBlock,
}
