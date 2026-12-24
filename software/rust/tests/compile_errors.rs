//! Checks that the macros reject misuse at compile time: each case must fail to compile against the crate, and the
//! compiler's output must contain the case's text: the macros' message, or the code of an error of rustc's own.

use std::fs;
use std::path::Path;
use std::process::Command;

/// What every case starts with; most break a rule in an event of `Inst`.
const PRELUDE: &str = r#"#![allow(unused)]
use eventtrace_rs::{Enum, Id, events, object};

#[object(name = "inst")]
struct Inst {
    #[id]
    id: u64,
    #[field]
    pc: u64,
}
"#;

/// The cases: a name, the text expected, and the code after `PRELUDE`.
fn cases() -> Vec<(&'static str, &'static str, String)> {
    let inst = |event: &str| format!("#[events(Inst)]\ntrait InstEvents {{ {event} }}\nfn main() {{}}\n");
    let registers =
        |event: &str| format!("#[events(name = \"Registers\")]\ntrait RegisterEvents {{ {event} }}\nfn main() {{}}\n");
    let whole = |code: &str| format!("{code}\nfn main() {{}}\n");
    vec![
        (
            "aborted_by_without_abort",
            "#[aborted_by] names what aborted the subject: it needs #[event(abort)]",
            inst("#[event(complete)] fn retire(&self, cycle: u64, #[aborted_by] by: Id<Inst>);"),
        ),
        (
            "blocked_by_without_blocks",
            "#[blocked_by] names what a blocked subject waits on: it needs #[event(blocks)]",
            inst("#[event] fn stall(&self, cycle: u64, #[blocked_by] by: Id<Inst>);"),
        ),
        (
            "blocks_without_subject",
            "an event without a subject begins no wait, so it cannot block",
            registers("#[event(blocks)] fn write(&self, cycle: u64, index: u8);"),
        ),
        (
            "constant_on_held_field",
            "a field the object holds is read from it, not set by a constant",
            inst("#[event(create, pc = 0)] fn fetch(&self, cycle: u64);"),
        ),
        (
            "constant_without_extra_field",
            "a constant in #[event(...)] sets one of the object's extra_fields",
            inst("#[event(create, stage = 0)] fn fetch(&self, cycle: u64);"),
        ),
        (
            "create_without_parent",
            "the create event records the parent: add inst",
            whole(
                r#"#[object(name = "uop")] struct Uop { #[id] id: u64, #[parent(Inst)] inst: u64 }
                #[events(Uop)] trait UopEvents { #[event(create)] fn make(&self, cycle: u64); }"#,
            ),
        ),
        (
            "enum_variant_with_fields",
            "a traced enum's variants hold no fields",
            whole("#[derive(Enum)] enum Cause { Hazard, Miss(u8) }"),
        ),
        // An event field named after an object field has its type.
        ("field_type_differs", "E0308", inst("#[event(create)] fn fetch(&self, cycle: u64, pc: u32);")),
        // A field the object holds is read from it: obj.et() does not take it.
        (
            "held_field_passed",
            "E0061",
            r#"#[events(Inst)] trait InstEvents { #[event(create)] fn fetch(&self, cycle: u64, pc: u64); }
            fn main() { Inst { id: 1, pc: 0x100 }.et().fetch(1, 0x100); }"#
                .into(),
        ),
        (
            "lifecycle_without_subject",
            "an event without a subject has no lifecycle",
            registers("#[event(create)] fn write(&self, cycle: u64, index: u8);"),
        ),
        (
            "object_with_two_ids",
            "an object has one ID: one #[id] field, or id = Self::method",
            whole(
                r#"#[object(name = "two", id = Self::trace_id)] struct Two { #[id] id: u64 }
                impl Two { fn trace_id(&self) -> u64 { self.id } }"#,
            ),
        ),
        (
            "object_without_id",
            "mark the field holding the object's ID #[id], or give id = Self::method",
            whole(r#"#[object(name = "none")] struct None { #[field] pc: u64 }"#),
        ),
        (
            "reserved_field_name",
            "subject is a reserved name: every record already has cycle, event_id, site_id, subject",
            inst("#[event] fn issue(&self, cycle: u64, subject: u8);"),
        ),
        (
            "role_without_id",
            "a role names an object: give the field an Id type",
            inst("#[event(blocks)] fn stall(&self, cycle: u64, #[blocked_by] by: u64);"),
        ),
        (
            "two_roles",
            "an event has at most one field with a role",
            inst("#[event(blocks)] fn stall(&self, cycle: u64, #[blocked_by] by: Id<Inst>, #[blocked_by] also: Id<Inst>);"),
        ),
        (
            "width_on_bool",
            "#[width(n)] needs an integer field, and n from 1 to its type's width",
            inst("#[event] fn mark(&self, cycle: u64, #[width(4)] taken: bool);"),
        ),
    ]
}

#[test]
fn misuse_does_not_compile() {
    // One scratch package with each case as a binary, so the crate and its dependencies build once for them all, at
    // the versions in the crate's lockfile.
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let package = Path::new(env!("CARGO_TARGET_TMPDIR")).join("compile_errors");
    let bin = package.join("src/bin");
    let _ = fs::remove_dir_all(&bin);
    fs::create_dir_all(&bin).unwrap();
    let manifest = format!(
        "[package]\nname = \"compile-errors\"\nedition = \"2024\"\npublish = false\n\n\
         [dependencies]\neventtrace-rs = {{ path = '{}' }}\n\n[workspace]\n",
        crate_dir.display()
    );
    fs::write(package.join("Cargo.toml"), manifest).unwrap();
    fs::copy(crate_dir.join("Cargo.lock"), package.join("Cargo.lock")).unwrap();
    let cases = cases();
    for (name, _, code) in &cases {
        fs::write(bin.join(format!("{name}.rs")), format!("{PRELUDE}\n{code}")).unwrap();
    }

    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let mut failures = Vec::new();
    for (name, expect, _) in &cases {
        let output = Command::new(&cargo)
            .args(["check", "--quiet", "--color", "never", "--bin", name, "--manifest-path"])
            .arg(package.join("Cargo.toml"))
            .arg("--target-dir")
            .arg(package.join("target"))
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        if output.status.success() {
            failures.push(format!("{name}: compiled, but must not"));
        } else if !stderr.contains(expect) {
            failures.push(format!("{name}: failed without `{expect}`:\n{stderr}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}
