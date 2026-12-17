use nano_agent_channels::{
    AnyValue, BinaryOpAggregate, Channel, ChannelError, CheckpointValue, EphemeralValue,
    ErasedChannel, LastValue, NamedBarrier, Topic, TopicUpdate, Untracked, overwrite_value,
};
use nano_agent_types::{ErrorCode, GraphError};
use serde_json::{Value, json};

fn roundtrip<C>(channel: &C) -> C
where
    C: Channel,
{
    let encoded = serde_json::to_value(channel.checkpoint()).expect("serialize checkpoint");
    let decoded: C::Checkpoint = serde_json::from_value(encoded).expect("deserialize checkpoint");
    channel.from_checkpoint(decoded)
}

fn concat_json(acc: Value, delta: Value) -> Value {
    let mut items = match acc {
        Value::Array(items) => items,
        other => vec![other],
    };
    match delta {
        Value::Array(mut extra) => items.append(&mut extra),
        other => items.push(other),
    }
    Value::Array(items)
}

#[test]
fn last_value_table_driven() {
    struct Case {
        name: &'static str,
        steps: Vec<(Vec<i64>, bool)>,
        expected: Option<i64>,
        follow_up: Vec<i64>,
        follow_up_changed: bool,
        after_follow_up: Option<i64>,
    }

    let cases = vec![
        Case {
            name: "empty",
            steps: vec![(vec![], false)],
            expected: None,
            follow_up: vec![],
            follow_up_changed: false,
            after_follow_up: None,
        },
        Case {
            name: "single write",
            steps: vec![(vec![5], true)],
            expected: Some(5),
            follow_up: vec![7],
            follow_up_changed: true,
            after_follow_up: Some(7),
        },
        Case {
            name: "sequential overwrite",
            steps: vec![(vec![1], true), (vec![], false), (vec![2], true)],
            expected: Some(2),
            follow_up: vec![3],
            follow_up_changed: true,
            after_follow_up: Some(3),
        },
    ];

    for case in cases {
        let mut channel = LastValue::<i64>::new();
        for (values, changed) in &case.steps {
            let actual = channel.apply(values).expect("valid last-value update");
            assert_eq!(actual, *changed, "{}: change flag", case.name);
        }
        assert_eq!(
            channel.get().ok().copied(),
            case.expected,
            "{}: value",
            case.name
        );
        assert_eq!(
            channel.is_available(),
            case.expected.is_some(),
            "{}: availability",
            case.name
        );

        let mut restored = roundtrip(&channel);
        assert_eq!(
            restored.get().ok().copied(),
            case.expected,
            "{}: restored value",
            case.name
        );
        assert_eq!(
            restored.is_available(),
            channel.is_available(),
            "{}: restored availability",
            case.name
        );

        let original_changed = channel.apply(&case.follow_up).expect("original follow-up");
        let restored_changed = restored.apply(&case.follow_up).expect("restored follow-up");
        assert_eq!(
            original_changed, case.follow_up_changed,
            "{}: follow-up flag",
            case.name
        );
        assert_eq!(
            restored_changed, original_changed,
            "{}: restored follow-up flag",
            case.name
        );
        assert_eq!(
            channel.get().ok().copied(),
            case.after_follow_up,
            "{}: follow-up value",
            case.name
        );
        assert_eq!(
            restored.get().ok().copied(),
            case.after_follow_up,
            "{}: restored follow-up value",
            case.name
        );
    }
}

#[test]
fn last_value_rejects_concurrent_writes_without_mutating() {
    let mut channel = LastValue::<i64>::with_value(1);
    let error = channel.update(&[2, 3]).unwrap_err();
    assert_eq!(error.error_code(), ErrorCode::InvalidConcurrentGraphUpdate);
    assert_eq!(channel.get().ok().copied(), Some(1));
}

#[test]
fn any_value_table_driven() {
    struct Case {
        name: &'static str,
        steps: Vec<(Vec<i64>, bool)>,
        expected: Option<i64>,
        follow_up: Vec<i64>,
        follow_up_changed: bool,
        after_follow_up: Option<i64>,
    }

    let cases = vec![
        Case {
            name: "empty",
            steps: vec![(vec![], false)],
            expected: None,
            follow_up: vec![1, 2],
            follow_up_changed: true,
            after_follow_up: Some(2),
        },
        Case {
            name: "last write wins",
            steps: vec![(vec![1, 2, 3], true)],
            expected: Some(3),
            follow_up: vec![],
            follow_up_changed: true,
            after_follow_up: None,
        },
        Case {
            name: "cleared by empty step",
            steps: vec![(vec![9], true), (vec![], true)],
            expected: None,
            follow_up: vec![],
            follow_up_changed: false,
            after_follow_up: None,
        },
        Case {
            name: "persists across writes",
            steps: vec![(vec![4], true), (vec![5], true)],
            expected: Some(5),
            follow_up: vec![],
            follow_up_changed: true,
            after_follow_up: None,
        },
    ];

    for case in cases {
        let mut channel = AnyValue::<i64>::new();
        for (values, changed) in &case.steps {
            let actual = channel.apply(values).expect("valid any-value update");
            assert_eq!(actual, *changed, "{}: change flag", case.name);
        }
        assert_eq!(
            channel.get().ok().copied(),
            case.expected,
            "{}: value",
            case.name
        );

        let mut restored = roundtrip(&channel);
        assert_eq!(
            restored.get().ok().copied(),
            case.expected,
            "{}: restored value",
            case.name
        );

        let original_changed = channel.apply(&case.follow_up).expect("original follow-up");
        let restored_changed = restored.apply(&case.follow_up).expect("restored follow-up");
        assert_eq!(
            original_changed, case.follow_up_changed,
            "{}: follow-up flag",
            case.name
        );
        assert_eq!(
            restored_changed, original_changed,
            "{}: restored follow-up flag",
            case.name
        );
        assert_eq!(
            channel.get().ok().copied(),
            case.after_follow_up,
            "{}: follow-up value",
            case.name
        );
        assert_eq!(
            restored.get().ok().copied(),
            case.after_follow_up,
            "{}: restored follow-up value",
            case.name
        );
    }
}

#[test]
fn ephemeral_value_table_driven() {
    struct Case {
        name: &'static str,
        guard: bool,
        steps: Vec<(Vec<i64>, bool)>,
        expected: Option<i64>,
        follow_up: Vec<i64>,
        follow_up_changed: bool,
        after_follow_up: Option<i64>,
    }

    let cases = vec![
        Case {
            name: "clears on empty step",
            guard: true,
            steps: vec![(vec![5], true), (vec![], true), (vec![], false)],
            expected: None,
            follow_up: vec![],
            follow_up_changed: false,
            after_follow_up: None,
        },
        Case {
            name: "held until empty write",
            guard: true,
            steps: vec![(vec![5], true)],
            expected: Some(5),
            follow_up: vec![],
            follow_up_changed: true,
            after_follow_up: None,
        },
        Case {
            name: "unguarded last write wins",
            guard: false,
            steps: vec![(vec![1, 2, 3], true)],
            expected: Some(3),
            follow_up: vec![4, 5],
            follow_up_changed: true,
            after_follow_up: Some(5),
        },
    ];

    for case in cases {
        let mut channel = EphemeralValue::<i64>::with_guard(case.guard);
        for (values, changed) in &case.steps {
            let actual = channel.apply(values).expect("ephemeral update");
            assert_eq!(actual, *changed, "{}: change flag", case.name);
        }
        assert_eq!(
            channel.get().ok().copied(),
            case.expected,
            "{}: value",
            case.name
        );

        let mut restored = roundtrip(&channel);
        assert_eq!(restored.is_guarded(), case.guard, "{}: guard", case.name);
        assert_eq!(
            restored.get().ok().copied(),
            case.expected,
            "{}: restored value",
            case.name
        );

        let original_changed = channel.apply(&case.follow_up).expect("original follow-up");
        let restored_changed = restored.apply(&case.follow_up).expect("restored follow-up");
        assert_eq!(
            original_changed, case.follow_up_changed,
            "{}: follow-up flag",
            case.name
        );
        assert_eq!(
            restored_changed, original_changed,
            "{}: restored follow-up flag",
            case.name
        );
        assert_eq!(
            channel.get().ok().copied(),
            case.after_follow_up,
            "{}: follow-up value",
            case.name
        );
        assert_eq!(
            restored.get().ok().copied(),
            case.after_follow_up,
            "{}: restored follow-up value",
            case.name
        );
    }
}

#[test]
fn ephemeral_value_guard_survives_restore() {
    let mut channel = EphemeralValue::<i64>::new();
    channel.update(&[1]).expect("write");
    let mut restored = roundtrip(&channel);

    let error = channel.update(&[2, 3]).unwrap_err();
    assert!(matches!(error, ChannelError::InvalidUpdate(_)));
    let restored_error = restored.update(&[2, 3]).unwrap_err();
    assert!(matches!(restored_error, ChannelError::InvalidUpdate(_)));
    assert_eq!(restored.get().ok().copied(), Some(1));
}

#[test]
fn untracked_table_driven() {
    struct Case {
        name: &'static str,
        guard: bool,
        steps: Vec<(Vec<i64>, bool)>,
        before_restore: Option<i64>,
        follow_up: Vec<i64>,
        follow_up_changed: bool,
        original_after: Option<i64>,
        restored_after: Option<i64>,
    }

    let cases = vec![
        Case {
            name: "empty",
            guard: true,
            steps: vec![(vec![], false)],
            before_restore: None,
            follow_up: vec![],
            follow_up_changed: false,
            original_after: None,
            restored_after: None,
        },
        Case {
            name: "value is not checkpointed",
            guard: true,
            steps: vec![(vec![5], true)],
            before_restore: Some(5),
            follow_up: vec![6],
            follow_up_changed: true,
            original_after: Some(6),
            restored_after: Some(6),
        },
        Case {
            name: "unguarded multiple writes",
            guard: false,
            steps: vec![(vec![1, 2, 3], true)],
            before_restore: Some(3),
            follow_up: vec![4, 5],
            follow_up_changed: true,
            original_after: Some(5),
            restored_after: Some(5),
        },
    ];

    for case in cases {
        let mut channel = Untracked::<i64>::with_guard(case.guard);
        for (values, changed) in &case.steps {
            let actual = channel.apply(values).expect("untracked update");
            assert_eq!(actual, *changed, "{}: change flag", case.name);
        }
        assert_eq!(
            channel.get().ok().copied(),
            case.before_restore,
            "{}: original value",
            case.name
        );
        assert_eq!(
            serde_json::to_value(channel.checkpoint()).expect("serialize checkpoint"),
            json!({ "state": "empty" }),
            "{}: checkpoint",
            case.name
        );

        let mut restored = roundtrip(&channel);
        assert_eq!(
            restored.is_guarded(),
            case.guard,
            "{}: restored guard",
            case.name
        );
        assert_eq!(
            restored.get().ok().copied(),
            None,
            "{}: restored is empty",
            case.name
        );

        let original_changed = channel.apply(&case.follow_up).expect("original follow-up");
        let restored_changed = restored.apply(&case.follow_up).expect("restored follow-up");
        assert_eq!(
            original_changed, case.follow_up_changed,
            "{}: follow-up flag",
            case.name
        );
        assert_eq!(
            restored_changed, original_changed,
            "{}: restored follow-up flag",
            case.name
        );
        assert_eq!(
            channel.get().ok().copied(),
            case.original_after,
            "{}: original follow-up value",
            case.name
        );
        assert_eq!(
            restored.get().ok().copied(),
            case.restored_after,
            "{}: restored follow-up value",
            case.name
        );
    }
}

#[test]
fn untracked_rejects_concurrent_writes_when_guarded() {
    let mut channel = Untracked::<i64>::new();
    let error = channel.update(&[1, 2]).unwrap_err();
    assert!(matches!(error, ChannelError::InvalidUpdate(_)));
    assert!(!channel.is_available());
}

#[test]
fn binary_op_aggregate_table_driven() {
    struct Case {
        name: &'static str,
        steps: Vec<(Vec<i64>, bool)>,
        expected: Option<i64>,
        follow_up: Vec<i64>,
        follow_up_changed: bool,
        after_follow_up: Option<i64>,
    }

    let cases = vec![
        Case {
            name: "empty",
            steps: vec![(vec![], false)],
            expected: None,
            follow_up: vec![1, 2],
            follow_up_changed: true,
            after_follow_up: Some(3),
        },
        Case {
            name: "reduces one batch",
            steps: vec![(vec![1, 2, 3], true)],
            expected: Some(6),
            follow_up: vec![4],
            follow_up_changed: true,
            after_follow_up: Some(10),
        },
        Case {
            name: "reduces across steps",
            steps: vec![(vec![2], true), (vec![], false), (vec![3, 4], true)],
            expected: Some(9),
            follow_up: vec![1],
            follow_up_changed: true,
            after_follow_up: Some(10),
        },
    ];

    for case in cases {
        let mut channel = BinaryOpAggregate::<i64>::new(|acc, delta| acc + delta);
        for (values, changed) in &case.steps {
            let actual = channel.apply(values).expect("aggregate update");
            assert_eq!(actual, *changed, "{}: change flag", case.name);
        }
        assert_eq!(
            channel.get().ok().copied(),
            case.expected,
            "{}: value",
            case.name
        );

        let mut restored = roundtrip(&channel);
        assert_eq!(
            restored.get().ok().copied(),
            case.expected,
            "{}: restored value",
            case.name
        );

        let original_changed = channel.apply(&case.follow_up).expect("original follow-up");
        let restored_changed = restored.apply(&case.follow_up).expect("restored follow-up");
        assert_eq!(
            original_changed, case.follow_up_changed,
            "{}: follow-up flag",
            case.name
        );
        assert_eq!(
            restored_changed, original_changed,
            "{}: restored follow-up flag",
            case.name
        );
        assert_eq!(
            channel.get().ok().copied(),
            case.after_follow_up,
            "{}: follow-up value",
            case.name
        );
        assert_eq!(
            restored.get().ok().copied(),
            case.after_follow_up,
            "{}: restored follow-up value",
            case.name
        );
    }
}

#[test]
fn binary_op_aggregate_initial_value_and_restore() {
    let mut channel = BinaryOpAggregate::with_initial(|acc, delta| acc + delta, 10);
    assert_eq!(channel.get().ok().copied(), Some(10));
    assert!(channel.apply(&[5]).expect("reduce"));

    let mut restored = roundtrip(&channel);
    assert_eq!(restored.get().ok().copied(), Some(15));
    assert!(restored.apply(&[1]).expect("reduce after restore"));
    assert_eq!(restored.get().ok().copied(), Some(16));

    let empty_restored = channel.from_checkpoint(CheckpointValue::Empty);
    assert_eq!(empty_restored.get().ok().copied(), Some(10));
}

#[test]
fn binary_op_aggregate_handles_overwrite_sentinels() {
    let mut channel = BinaryOpAggregate::<Value>::new(concat_json);
    assert!(channel.apply(&[json!([1])]).expect("seed"));
    assert_eq!(channel.get().ok(), Some(&json!([1])));

    let overwrite = overwrite_value(json!([9, 8])).expect("build overwrite");
    assert!(
        channel
            .apply(&[overwrite.clone(), json!([3])])
            .expect("overwrite")
    );
    assert_eq!(
        channel.get().ok(),
        Some(&json!([9, 8])),
        "writes after an overwrite are ignored"
    );

    let typed_form = json!({ "type": "__overwrite__", "value": [7] });
    assert!(channel.apply(&[typed_form]).expect("typed overwrite"));
    assert_eq!(channel.get().ok(), Some(&json!([7])));

    let second_overwrite = overwrite_value(json!([6])).expect("build overwrite");
    let error = channel
        .apply(&[overwrite.clone(), second_overwrite])
        .unwrap_err();
    assert_eq!(error.error_code(), ErrorCode::InvalidConcurrentGraphUpdate);
    assert_eq!(
        channel.get().ok(),
        Some(&json!([7])),
        "failed batch leaves state untouched"
    );

    let mut fresh = BinaryOpAggregate::<Value>::new(concat_json);
    assert!(fresh.apply(&[overwrite]).expect("first overwrite"));
    assert_eq!(fresh.get().ok(), Some(&json!([9, 8])));
}

#[test]
fn topic_table_driven() {
    struct Case {
        name: &'static str,
        accumulate: bool,
        steps: Vec<(Vec<TopicUpdate<i64>>, bool)>,
        expected: Option<Vec<i64>>,
        follow_up: Vec<TopicUpdate<i64>>,
        follow_up_changed: bool,
        after_follow_up: Option<Vec<i64>>,
    }

    let cases = vec![
        Case {
            name: "collects and flattens one step",
            accumulate: false,
            steps: vec![(vec![TopicUpdate::many([1, 2]), TopicUpdate::one(3)], true)],
            expected: Some(vec![1, 2, 3]),
            follow_up: vec![],
            follow_up_changed: true,
            after_follow_up: None,
        },
        Case {
            name: "resets across steps",
            accumulate: false,
            steps: vec![
                (vec![TopicUpdate::one(1)], true),
                (vec![TopicUpdate::one(2)], true),
            ],
            expected: Some(vec![2]),
            follow_up: vec![],
            follow_up_changed: true,
            after_follow_up: None,
        },
        Case {
            name: "accumulates across steps",
            accumulate: true,
            steps: vec![
                (vec![TopicUpdate::one(1)], true),
                (vec![TopicUpdate::many([2, 3])], true),
                (vec![], false),
            ],
            expected: Some(vec![1, 2, 3]),
            follow_up: vec![],
            follow_up_changed: false,
            after_follow_up: Some(vec![1, 2, 3]),
        },
        Case {
            name: "empty",
            accumulate: false,
            steps: vec![(vec![], false)],
            expected: None,
            follow_up: vec![],
            follow_up_changed: false,
            after_follow_up: None,
        },
    ];

    for case in cases {
        let mut channel = Topic::<i64>::with_accumulate(case.accumulate);
        for (updates, changed) in &case.steps {
            let actual = channel.apply(updates).expect("topic update");
            assert_eq!(actual, *changed, "{}: change flag", case.name);
        }
        assert_eq!(
            channel.get().ok().cloned(),
            case.expected,
            "{}: value",
            case.name
        );

        let mut restored = roundtrip(&channel);
        assert_eq!(
            restored.is_accumulating(),
            case.accumulate,
            "{}: accumulate flag",
            case.name
        );
        assert_eq!(
            restored.get().ok().cloned(),
            case.expected,
            "{}: restored value",
            case.name
        );

        let original_changed = channel.apply(&case.follow_up).expect("original follow-up");
        let restored_changed = restored.apply(&case.follow_up).expect("restored follow-up");
        assert_eq!(
            original_changed, case.follow_up_changed,
            "{}: follow-up flag",
            case.name
        );
        assert_eq!(
            restored_changed, original_changed,
            "{}: restored follow-up flag",
            case.name
        );
        assert_eq!(
            channel.get().ok().cloned(),
            case.after_follow_up,
            "{}: follow-up value",
            case.name
        );
        assert_eq!(
            restored.get().ok().cloned(),
            case.after_follow_up,
            "{}: restored follow-up value",
            case.name
        );
    }
}

#[test]
fn topic_update_serde_flattens_arrays_and_scalars() {
    let many: TopicUpdate<i64> = serde_json::from_value(json!([1, 2])).expect("many");
    assert_eq!(many, TopicUpdate::Many(vec![1, 2]));
    let one: TopicUpdate<i64> = serde_json::from_value(json!(7)).expect("one");
    assert_eq!(one, TopicUpdate::One(7));
    assert_eq!(
        serde_json::to_value(TopicUpdate::many([1, 2])).expect("serialize many"),
        json!([1, 2])
    );
}

#[test]
fn named_barrier_table_driven() {
    struct Case {
        name: &'static str,
        steps: Vec<(Vec<&'static str>, bool)>,
        expected_available: bool,
    }

    let cases = vec![
        Case {
            name: "waits for all names",
            steps: vec![(vec!["a"], true), (vec!["a"], false), (vec!["b"], true)],
            expected_available: true,
        },
        Case {
            name: "partial arrivals",
            steps: vec![(vec!["a"], true)],
            expected_available: false,
        },
        Case {
            name: "empty step",
            steps: vec![(vec![], false)],
            expected_available: false,
        },
        Case {
            name: "simultaneous arrivals",
            steps: vec![(vec!["b", "a"], true)],
            expected_available: true,
        },
    ];

    for case in cases {
        let mut barrier = NamedBarrier::new(["a", "b"]);
        for (values, changed) in &case.steps {
            let input: Vec<String> = values.iter().map(|value| (*value).to_owned()).collect();
            let actual = barrier.apply(&input).expect("valid barrier update");
            assert_eq!(actual, *changed, "{}: change flag", case.name);
        }
        assert_eq!(
            barrier.is_available(),
            case.expected_available,
            "{}: availability",
            case.name
        );
        assert_eq!(
            barrier.get().is_ok(),
            case.expected_available,
            "{}: readable",
            case.name
        );

        let mut restored = roundtrip(&barrier);
        assert_eq!(
            restored.is_available(),
            case.expected_available,
            "{}: restored availability",
            case.name
        );
        let consumed = barrier.consume();
        let restored_consumed = restored.consume();
        assert_eq!(consumed, case.expected_available, "{}: consume", case.name);
        assert_eq!(
            restored_consumed, consumed,
            "{}: restored consume",
            case.name
        );
        assert!(
            !barrier.is_available(),
            "{}: emptied after consume",
            case.name
        );
        assert!(!restored.is_available(), "{}: restored emptied", case.name);

        let next_name = if case.expected_available { "a" } else { "b" };
        let next = vec![next_name.to_owned()];
        let original_change = barrier.apply(&next).expect("original follow-up");
        let restored_change = restored.apply(&next).expect("restored follow-up");
        assert_eq!(
            original_change, restored_change,
            "{}: follow-up consistency",
            case.name
        );
        assert_eq!(
            barrier.is_available(),
            restored.is_available(),
            "{}: follow-up availability",
            case.name
        );
    }
}

#[test]
fn named_barrier_rejects_unknown_names_atomically() {
    let mut barrier = NamedBarrier::new(["a", "b"]);
    let error = barrier.update(&["c".to_owned()]).unwrap_err();
    assert!(matches!(error, ChannelError::InvalidUpdate(_)));

    let error = barrier
        .update(&["a".to_owned(), "z".to_owned()])
        .unwrap_err();
    assert_eq!(error.error_code(), ErrorCode::InvalidUpdate);
    assert!(!barrier.seen().contains("a"));
    assert!(!barrier.is_available());
}

#[test]
fn erased_channel_roundtrip_and_errors() {
    let mut channel = ErasedChannel::new(LastValue::<Value>::new());
    assert!(!channel.is_available());
    assert_eq!(channel.get(), Err(ChannelError::EmptyChannel));
    assert!(channel.update(&[json!(1)]).expect("write"));
    assert_eq!(channel.get().expect("value"), json!(1));

    let checkpoint = channel.checkpoint().expect("checkpoint");
    assert_eq!(checkpoint, json!({ "state": "value", "value": 1 }));
    let mut restored = channel.restore(checkpoint).expect("restore");
    assert_eq!(restored.get().expect("restored value"), json!(1));
    assert!(restored.update(&[json!(2)]).expect("write"));
    assert_eq!(restored.get().expect("value"), json!(2));

    let error = restored.update(&[json!(3), json!(4)]).unwrap_err();
    assert_eq!(error.error_code(), ErrorCode::InvalidConcurrentGraphUpdate);
    let error = channel.restore(json!({ "state": "bogus" })).unwrap_err();
    assert!(matches!(error, ChannelError::Serialization(_)));
}

#[test]
fn erased_channel_updates_topic_and_restores_aggregate() {
    let mut topic = ErasedChannel::new(Topic::<Value>::new());
    assert!(topic.update(&[json!([1, 2]), json!(3)]).expect("topic"));
    assert_eq!(topic.get().expect("topic value"), json!([1, 2, 3]));
    assert!(topic.update(&[]).expect("clear topic"));
    assert!(!topic.is_available());

    let mut aggregate = ErasedChannel::new(BinaryOpAggregate::<i64>::new(|acc, delta| acc + delta));
    assert!(aggregate.update(&[json!(1), json!(2)]).expect("aggregate"));
    let checkpoint = aggregate.checkpoint().expect("checkpoint");
    let mut restored = aggregate.restore(checkpoint).expect("restore");
    assert!(restored.update(&[json!(4)]).expect("continue aggregate"));
    assert_eq!(restored.get().expect("aggregate value"), json!(7));
}

#[test]
fn last_value_checkpoint_preserves_json_null() {
    let mut channel = LastValue::<Value>::new();
    channel.update(&[Value::Null]).expect("write null");
    assert!(channel.is_available());
    assert_eq!(channel.get(), Ok(&Value::Null));

    let restored = roundtrip(&channel);
    assert!(restored.is_available());
    assert_eq!(restored.get(), Ok(&Value::Null));
    assert_eq!(
        serde_json::to_value(channel.checkpoint()).expect("serialize checkpoint"),
        json!({ "state": "value", "value": null })
    );
}

#[test]
fn channel_errors_map_to_stable_codes_and_graph_errors() {
    let cases = [
        (ChannelError::EmptyChannel, ErrorCode::EmptyChannel),
        (
            ChannelError::InvalidUpdate("bad".into()),
            ErrorCode::InvalidUpdate,
        ),
        (
            ChannelError::InvalidConcurrentUpdate("conflict".into()),
            ErrorCode::InvalidConcurrentGraphUpdate,
        ),
        (
            ChannelError::Serialization("broken".into()),
            ErrorCode::Serialization,
        ),
    ];

    for (error, code) in cases {
        assert_eq!(error.error_code(), code);
        let graph_error = GraphError::from(error);
        assert_eq!(graph_error.error_code(), code);
    }

    assert_eq!(
        ChannelError::EmptyChannel.into_graph_error("messages"),
        GraphError::EmptyChannel {
            channel: "messages".into()
        }
    );
}
