use proptest::prelude::*;

use kbmcp_domain::tasks::{parse_line, serialize};

fn arb_date() -> impl Strategy<Value = String> {
    (2020i32..2030, 1u32..13, 1u32..29).prop_map(|(y, m, d)| format!("{y:04}-{m:02}-{d:02}"))
}

fn arb_marker() -> impl Strategy<Value = &'static str> {
    prop_oneof![Just(" "), Just("x"), Just("/"), Just("-"),]
}

fn arb_priority() -> impl Strategy<Value = &'static str> {
    prop_oneof![Just(""), Just(" ⏫"), Just(" 🔼"), Just(" 🔽"), Just(" ⏬"),]
}

fn arb_task_text() -> impl Strategy<Value = String> {
    "[a-zA-Z][a-zA-Z0-9 ]{1,30}".prop_map(|s| s.trim().to_owned())
}

fn arb_task_line() -> impl Strategy<Value = String> {
    (
        arb_marker(),
        arb_task_text(),
        arb_priority(),
        proptest::option::of(arb_date()),
        proptest::option::of(arb_date()),
    )
        .prop_map(|(marker, text, priority, due, scheduled)| {
            let mut line = format!("- [{marker}] {text}{priority}");
            if let Some(d) = due {
                line.push_str(&format!(" 📅 {d}"));
            }
            if let Some(s) = scheduled {
                line.push_str(&format!(" ⏳ {s}"));
            }
            line
        })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1000))]

    #[test]
    fn task_round_trip(line in arb_task_line()) {
        let parsed = parse_line(&line);
        prop_assert!(parsed.is_some(), "failed to parse: {line}");
        let task = parsed.unwrap();
        let serialized = serialize(&task);
        prop_assert_eq!(&serialized, &line, "round-trip failed");
    }
}
