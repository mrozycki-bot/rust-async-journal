//! `open_system` with each `Namespace` variant, on a live journald with the default
//! namespace and the namespace `ns1` (PLAN.md 5.11, DESIGN.md 6.7). Entries are found by
//! the `TEST_ID` of the writer that sent them.

#[macro_use]
mod common;

use std::time::Duration;

use async_journal::{Error, Journal, Namespace};
use common::{is_pending, message_of, read_messages, wait_until_written, LiveWriter};

fn named(name: &str) -> Namespace {
    Namespace::Named(name.to_owned())
}

fn named_and_default(name: &str) -> Namespace {
    Namespace::NamedAndDefault(name.to_owned())
}

/// The `MESSAGE` of every entry of `writer` that `namespace` returns, in the order they come.
async fn read(namespace: Namespace, writer: &LiveWriter) -> Vec<String> {
    let mut journal = Journal::open_system(namespace).unwrap();
    journal.add_filter(writer.filter()).unwrap();
    read_messages(journal).await
}

fn numbered(tag: &str, count: u32) -> Vec<String> {
    (0..count).map(|i| format!("{tag}-{i}")).collect()
}

/// Sends `count` entries `<tag>-<i>` and waits until journald has written them, which
/// `Namespace::All` shows whichever namespace they went to.
async fn send_and_wait(writer: &LiveWriter, tag: &str, count: u32) {
    for i in 0..count {
        writer.send_message(&format!("{tag}-{i}"));
    }
    wait_until_written(
        || {
            let mut journal = Journal::open_system(Namespace::All).unwrap();
            journal.add_filter(writer.filter()).unwrap();
            journal
        },
        count as usize,
    )
    .await;
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn entries_of_ns1_come_from_named_named_and_default_and_all_but_not_default() {
    let writer = LiveWriter::new(Some("ns1"));
    send_and_wait(&writer, "in-ns1", 5).await;
    let expected = numbered("in-ns1", 5);
    assert_eq!(read(named("ns1"), &writer).await, expected);
    assert_eq!(read(named_and_default("ns1"), &writer).await, expected);
    assert_eq!(read(Namespace::All, &writer).await, expected);
    assert_eq!(
        read(Namespace::Default, &writer).await,
        Vec::<String>::new()
    );
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn entries_of_the_default_namespace_come_from_default_named_and_default_and_all_but_not_named(
) {
    let writer = LiveWriter::new(None);
    send_and_wait(&writer, "in-default", 5).await;
    let expected = numbered("in-default", 5);
    assert_eq!(read(Namespace::Default, &writer).await, expected);
    assert_eq!(read(named_and_default("ns1"), &writer).await, expected);
    assert_eq!(read(Namespace::All, &writer).await, expected);
    assert_eq!(read(named("ns1"), &writer).await, Vec::<String>::new());
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn named_and_default_returns_both_namespaces_and_each_one_in_order() {
    let in_ns1 = LiveWriter::new(Some("ns1"));
    let in_default = LiveWriter::new(None);
    send_and_wait(&in_ns1, "both-ns1", 4).await;
    send_and_wait(&in_default, "both-default", 4).await;
    // One filter that matches both writers (`add_filter` twice means OR, DESIGN.md B3).
    let both = |namespace: Namespace| {
        let mut journal = Journal::open_system(namespace).unwrap();
        journal.add_filter(in_ns1.filter()).unwrap();
        journal.add_filter(in_default.filter()).unwrap();
        journal
    };
    for namespace in [named_and_default("ns1"), Namespace::All] {
        let messages = read_messages(both(namespace.clone())).await;
        // The order between the two namespaces is the order of their timestamps; what is
        // checked is that each namespace's entries are all there, each in its own order.
        let of = |prefix: &str| -> Vec<String> {
            messages
                .iter()
                .filter(|message| message.starts_with(prefix))
                .cloned()
                .collect()
        };
        assert_eq!(of("both-ns1"), numbered("both-ns1", 4), "{namespace:?}");
        assert_eq!(
            of("both-default"),
            numbered("both-default", 4),
            "{namespace:?}"
        );
        assert_eq!(messages.len(), 8, "{namespace:?}");
    }
}

#[tokio::test]
#[ignore = "needs the test container; run just test"]
async fn a_namespace_that_does_not_exist_opens_and_returns_no_entries() {
    // DESIGN.md 6.7: libsystemd gives no feedback on a wrong namespace name. Not even
    // entries of other namespaces turn up (no filter is set, so anything would show).
    let missing = Journal::open_system(named("no-such-namespace")).unwrap();
    assert_eq!(read_messages(missing).await, Vec::<String>::new());
    let mut stream = Journal::open_system(named("no-such-namespace"))
        .unwrap()
        .follow(message_of);
    assert!(is_pending(&mut stream, Duration::from_millis(300)).await);
}

#[test]
#[ignore = "needs the test container; run just test"]
fn a_name_that_can_never_be_a_namespace_is_an_invalid_argument() {
    for name in ["", ".", "..", "a/b", "with\0nul"] {
        for namespace in [named(name), named_and_default(name)] {
            let error = Journal::open_system(namespace.clone()).unwrap_err();
            assert!(
                matches!(
                    error,
                    Error::InvalidArgument {
                        what: "namespace",
                        ..
                    }
                ),
                "{namespace:?}: {error:?}"
            );
        }
    }
}
