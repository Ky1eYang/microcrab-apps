//! Reconnect only through the public read-only method, including the last cursor.
use super::*;

pub(super) async fn every_cursor(
    fixture: &Fixture,
    rpc: &str,
    bearer: &str,
    alias: &str,
    message: &str,
    positions: Vec<(String, usize)>,
    frame_limit: Option<usize>,
) {
    let request = async |cursor: &str| {
        send(
            fixture,
            rpc_request(rpc, bearer)
                .header("accept", "text/event-stream")
                .header("last-event-id", cursor),
            rpc_body(json!("resume"), "tasks/resubscribe", json!({"id":alias})),
        )
        .await
    };
    for (cursor, prefix) in positions {
        let response = request(&cursor).await;
        assert_eq!(response.headers()["content-type"], "text/event-stream");
        let mut stream = response.into_body().into_data_stream();
        let mut reconstructed = message[..prefix].to_owned();
        let mut terminal = false;
        let mut working = false;
        while let Some(item) = tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .unwrap()
        {
            assert!(!terminal, "unexpected event after terminal");
            let frame = String::from_utf8(item.unwrap().to_vec()).unwrap();
            let (id, ev) = parse_a2a_sse(&frame, &json!("resume"), frame_limit);
            assert_eq!(ev["taskId"], alias);
            match ev["kind"].as_str().unwrap() {
                "artifact-update" => {
                    assert_eq!(ev["append"], !reconstructed.is_empty());
                    assert_eq!(ev["artifact"]["artifactId"], "reply-0");
                    reconstructed.push_str(ev["artifact"]["parts"][0]["text"].as_str().unwrap());
                    assert_eq!(ev["lastChunk"], reconstructed.len() == message.len());
                    if let Some((index, offset)) = id.split_once(':') {
                        assert_eq!(index, "2");
                        assert_eq!(offset, reconstructed.len().to_string());
                    }
                }
                "status-update" if id == "1" => {
                    assert!(!working && reconstructed.is_empty());
                    assert_eq!(ev["status"]["state"], "working");
                    working = true;
                }
                "status-update" => {
                    assert_eq!(id, "3");
                    assert_eq!(ev["final"], true);
                    assert_eq!(ev["status"]["metadata"]["microcrab_reason"], "turn_settled");
                    terminal = true;
                }
                kind => panic!("unexpected replay kind {kind}"),
            }
        }
        assert_eq!(working, cursor == "0");
        assert_eq!(terminal, cursor != "3");
        assert_eq!(reconstructed, message, "failed on cursor {cursor}");
    }
    for bad in [
        "-1",
        "+1",
        "1:0",
        "01",
        "2:0",
        "2:100000",
        "2:3:4",
        "3:1",
        "4",
        "18446744073709551616",
    ] {
        assert_eq!(
            body(request(bad).await).await["error"]["code"],
            -32602,
            "{bad}"
        );
    }
    if frame_limit.is_some() {
        // This fixture starts with a four-byte UTF-8 scalar.
        assert_eq!(body(request("2:1").await).await["error"]["code"], -32602);
    }
}
