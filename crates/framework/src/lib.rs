//! The KB framework (plan 12): kinds, placement, frontmatter rules, task
//! syntax and templates, all loaded from `.kb/framework.toml`. Rust here
//! implements mechanisms only and never names a kind.

mod check;
mod classify;
mod conventions;
mod def;
mod field;
mod next;
mod pattern;
mod policy;
mod tasks;
mod template;

pub use check::{Severity, Violation};
pub use classify::{Classification, Role, Scope};
pub use conventions::{Audience, MarkerError};
pub use def::{
    Condition, DEFINITION, DefError, Extra, Form, Framework, Group, KindDef, LoadError, MembersDef,
    Nav, StandaloneTemplate, StateDef,
};
pub use field::{FieldDef, FieldType};
pub use next::{Bucket, Next, NextOptions, NextTask, NextTicket, Owner};
pub use pattern::{Bindings, Pattern};
pub use policy::{Category as PolicyCategory, Hit as PolicyHit, PolicySeverity};
pub use tasks::Task;
pub use template::{NewError, NewFile, NewOptions, slugify};
