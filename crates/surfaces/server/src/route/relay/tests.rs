use super::*;
use crate::manager::{
    dashboard::{Filter, Range, Window},
    preferences::PreferencesUpdate,
    providers::command as provider_command,
};
use axum::{
    body::{Body, to_bytes},
    http::Request,
    routing::post as axum_post,
};
use microcrab_generate_transport::Protocol;
use tokio::net::TcpListener;
use tower::ServiceExt as _;

#[test]
fn oversized_provider_request_has_no_upstream_status() {
    let (failure, outcome, upstream) =
        provider_failure(microcrab_generate_transport::Error::RequestTooLarge {
            required: 1001,
            budget: 1000,
            sent: false,
        });
    assert_eq!(failure.0, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(failure.value()["error"]["code"], "request_too_large");
    assert_eq!(
        failure.value()["error"]["message"],
        "Provider request requires 1001 bytes, exceeding its 1000-byte limit"
    );
    assert!(matches!(outcome, Outcome::LimitExceeded));
    assert_eq!(upstream, None);
}

#[test]
fn provider_status_detail_does_not_leak_upstream_text_to_relay() {
    let error = microcrab_generate_transport::Error::provider_status_with_detail(
        429,
        microcrab_generate_transport::ProviderStatusDetail::new(
            Some("rate_limit_exceeded"),
            Some("tokens"),
            Some("private-upstream-detail Bearer sk-secret12345678901234567890"),
        ),
    );
    let (failure, outcome, upstream) = provider_failure(error);
    assert_eq!(failure.0, StatusCode::BAD_GATEWAY);
    let body = serde_json::to_string(&failure.value()).unwrap();
    assert_eq!(failure.value()["error"]["code"], "provider_error");
    assert_eq!(
        failure.value()["error"]["message"],
        "Provider returned an HTTP error"
    );
    assert!(!body.contains("private-upstream-detail"));
    assert!(!body.contains("rate_limit_exceeded"));
    assert!(!body.contains("sk-secret"));
    assert!(matches!(outcome, Outcome::Unavailable));
    assert_eq!(upstream, Some(429));
}

struct FixtureClient {
    fail: bool,
}

#[async_trait::async_trait]
impl Client for FixtureClient {
    async fn complete(
        &self,
        _: &Content,
        _: &dyn microcrab_auditor::Auditor,
        _: &dyn microcrab_auditor::VariableView,
        _: CancellationToken,
    ) -> Result<microcrab_protocol::Response, microcrab_generate_transport::Error> {
        unreachable!("the relay consumes the streaming transport for both client formats")
    }

    async fn stream(
        &self,
        _: &Content,
        _: &dyn microcrab_auditor::Auditor,
        _: &dyn microcrab_auditor::VariableView,
        _: CancellationToken,
        events: Option<mpsc::Sender<ModelEvent>>,
    ) -> Result<microcrab_protocol::Response, microcrab_generate_transport::Error> {
        events
            .unwrap()
            .send(ModelEvent::TextDelta {
                text: "fixture answer".into(),
            })
            .await
            .unwrap();
        if self.fail {
            return Err(microcrab_generate_transport::Error::provider_status(502));
        }
        Ok(microcrab_protocol::Response {
            content: "fixture answer".into(),
            tool_calls: Vec::new(),
            usage: Usage {
                input_tokens: Some(2),
                output_tokens: Some(3),
                total_tokens: Some(5),
                samples: 1,
                ..Usage::default()
            },
            provider_metadata: None,
        })
    }
}

fn test_config(root: &std::path::Path) -> crate::config::Config {
    let mut raw: Value =
        serde_json::from_str(include_str!("../../../config.example.json")).unwrap();
    raw["agent"] = Value::Null;
    raw["auth"]["dev_oidc"] = json!(false);
    raw["auth"]["discovery"] = json!(false);
    raw["auth"]["issuer"] = json!("http://127.0.0.1:19091");
    raw["auth"]["authorization_endpoint"] = json!("http://127.0.0.1:19091/authorize");
    raw["auth"]["token_endpoint"] = json!("http://127.0.0.1:19091/token");
    raw["auth"]["jwks_uri"] = json!("http://127.0.0.1:19091/jwks");
    raw["auth"]["jwt_secret"] = json!("test-only-secret-at-least-thirty-two-characters");
    let mut config: crate::config::Config = serde_json::from_value(raw).unwrap();
    config.resolve(root).unwrap();
    let provider = config.provider.as_mut().unwrap();
    provider.endpoint = "https://provider.example.org/v1/chat/completions".into();
    provider.model = "test-model".into();
    config.relay.enabled = true;
    config.relay.validate().unwrap();
    config
}

#[test]
fn chat_subset_accepts_standard_openai_parameters_and_multimodal_images() {
    use chat::Chat;
    let rich = json!({
        "model": "user:proxy/vision-model",
        "temperature": 0.4,
        "top_p": 0.9,
        "stop": ["END"],
        "tool_choice": "auto",
        "reasoning_effort": "medium",
        "n": 1,
        "user": "alice",
        "messages": [
            {"role": "system", "content": "instructions"},
            {"role": "user", "content": [
                {"type": "text", "text": "describe"},
                {"type": "image_url", "image_url": {"url": "https://example.org/a.png"}}
            ]},
            {"role": "assistant", "tool_calls": [{"id": "call_1", "type": "function", "function": {"name": "f", "arguments": "{}"}}]},
            {"role": "tool", "tool_call_id": "call_1", "content": "result"}
        ],
        "tools": [{"type": "function", "function": {"name": "f", "parameters": {"type": "object"}}}]
    });
    let parsed: Chat = serde_json::from_value(rich.clone()).unwrap();
    assert_eq!(
        parsed
            .request_options()
            .unwrap()
            .reasoning_effort
            .as_deref(),
        Some("medium")
    );
    let content = parsed.content().unwrap();
    assert_eq!(content.system, "instructions");
    assert_eq!(content.items.len(), 3);

    // Rejects invalid image URL schemes, n > 1, and unmatched tool calls.
    for bad in [
        json!({"messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"file:///etc/passwd"}}]}]}),
        json!({"messages":[{"role":"user","content":"hi"}],"n":2}),
        json!({"messages":[{"role":"user","content":"hi"}],"temperature":3.0}),
    ] {
        assert!(
            serde_json::from_value::<Chat>(bad)
                .unwrap()
                .content()
                .is_err()
        );
    }
    let mut incomplete = rich;
    incomplete["messages"].as_array_mut().unwrap().pop();
    assert!(
        serde_json::from_value::<Chat>(incomplete)
            .unwrap()
            .content()
            .is_err()
    );
    assert!(
        usage(&Usage {
            samples: 1,
            ..Usage::default()
        })
        .is_none()
    );
}

#[tokio::test]
async fn relay_serves_owner_providers_plus_server_and_isolates_owners_and_records_usage() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mock_upstream = Router::new().route(
        "/v1/chat/completions",
        axum_post(|| async {
            Json(json!({
                "id": "upstream-1",
                "object": "chat.completion",
                "choices": [{"index": 0, "message": {"role": "assistant", "content": "from-user-provider"}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 11, "completion_tokens": 7, "total_tokens": 18}
            }))
        }),
    );
    let upstream_task = tokio::spawn(async move {
        let _ = axum::serve(listener, mock_upstream).await;
    });

    let root = tempfile::tempdir().unwrap();
    let mut config = test_config(root.path());
    config.relay.allow_http_loopback = true;
    let auth = crate::auth::Auth::new(config.auth.clone()).unwrap();
    let manager = crate::manager::Manager::new(config).await.unwrap();

    // Owner A registers a private provider; Owner B registers another private provider.
    let register_provider = |owner: String, id: String, model: String| {
        let mgr = &manager;
        async move {
            provider_command(
                mgr,
                &owner,
                "provider.set",
                json!({
                    "provider_id": id,
                    "expected_revision": 0,
                    "provider": {
                        "name": id,
                        "protocol": "openai-compatible",
                        "endpoint": format!("http://{addr}/v1/chat/completions"),
                        "auth": "native",
                        "timeout_ms": 5000,
                        "max_request_bytes": null,
                        "models": [{"id": model}]
                    },
                    "api_key": null
                }),
            )
            .await
            .unwrap();
        }
    };
    register_provider("owner-a".into(), "user:alpha".into(), "alpha-model".into()).await;
    register_provider("owner-b".into(), "user:beta".into(), "beta-model".into()).await;

    let key_a = manager
        .relay_keys
        .create("owner-a", Default::default())
        .await
        .unwrap();
    let app = router(Arc::new(Application {
        auth,
        manager: manager.clone(),
    }));

    // 1. Owner A's /v1/models sees configured + user:alpha, NEVER user:beta.
    let models_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/models")
                .header(header::AUTHORIZATION, format!("Bearer {}", key_a.secret))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(models_res.status(), StatusCode::OK);
    let models_json: Value =
        serde_json::from_slice(&to_bytes(models_res.into_body(), 16 * 1024).await.unwrap())
            .unwrap();
    let model_ids: Vec<_> = models_json["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap())
        .collect();
    assert!(model_ids.contains(&"configured/test-model"));
    assert!(model_ids.contains(&"user:alpha/alpha-model"));
    assert!(!model_ids.contains(&"user:beta/beta-model"));

    // 2. Owner A cannot invoke Owner B's private provider even with explicit ID.
    let cross_owner = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header(header::AUTHORIZATION, format!("Bearer {}", key_a.secret))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"model":"user:beta/beta-model","messages":[{"role":"user","content":"hi"}]})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cross_owner.status(), StatusCode::NOT_FOUND);

    // 3. Mixed session cookie + bearer key is rejected; cross-origin with valid key is allowed.
    let cookie_mix = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/models")
                .header(header::AUTHORIZATION, format!("Bearer {}", key_a.secret))
                .header(header::COOKIE, "microcrab_session=anything")
                .header(header::ORIGIN, "https://app.example.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cookie_mix.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        cookie_mix
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .and_then(|v| v.to_str().ok()),
        Some("*")
    );

    let preflight = app
        .clone()
        .oneshot(
            Request::builder()
                .method("OPTIONS")
                .uri("/v1/chat/completions")
                .header(header::ORIGIN, "https://app.example.com")
                .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
                .header(
                    header::ACCESS_CONTROL_REQUEST_HEADERS,
                    "authorization, content-type",
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(preflight.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        preflight
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .and_then(|v| v.to_str().ok()),
        Some("*")
    );
    assert_eq!(
        preflight
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_HEADERS)
            .and_then(|v| v.to_str().ok()),
        Some("authorization, content-type")
    );

    let cors_models = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/models")
                .header(header::AUTHORIZATION, format!("Bearer {}", key_a.secret))
                .header(header::ORIGIN, "https://app.example.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cors_models.status(), StatusCode::OK);
    assert_eq!(
        cors_models
            .headers()
            .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .and_then(|v| v.to_str().ok()),
        Some("*")
    );

    // 4. Account preference accepts Owner A's private `user:alpha/alpha-model` as default relay model.
    let pref_update = PreferencesUpdate::parse(
        json!({
            "expected_revision": 0,
            "dashboard_default_range": "7d",
            "low_cache_hit_warn_pct": null,
            "relay_default_selection": {"provider_id": "user:alpha", "model": "alpha-model"}
        })
        .to_string()
        .as_bytes(),
    )
    .unwrap();
    manager
        .update_preferences("owner-a", pref_update)
        .await
        .unwrap();

    // 5. Relay call omitting `model` resolves Owner A's account default (`user:alpha/alpha-model`),
    // forwards upstream, records into Owner A's Dashboard usage, and updates key usage stats.
    let chat_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header(header::AUTHORIZATION, format!("Bearer {}", key_a.secret))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "temperature": 0.3,
                        "messages": [{"role": "user", "content": "hello"}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(chat_res.status(), StatusCode::OK);
    let chat_json: Value =
        serde_json::from_slice(&to_bytes(chat_res.into_body(), 16 * 1024).await.unwrap()).unwrap();
    assert_eq!(chat_json["model"], "user:alpha/alpha-model");
    assert_eq!(
        chat_json["choices"][0]["message"]["content"],
        "from-user-provider"
    );
    assert_eq!(chat_json["usage"]["total_tokens"], 18);

    // Key stats updated without bumping config revision.
    let listed = manager.relay_keys.list("owner-a").await.unwrap();
    assert_eq!(listed[0].request_count, 1);
    assert!(listed[0].last_used_at_ms.is_some());
    assert_eq!(listed[0].revision, 1);

    // Usage recorded strictly in Owner A's Dashboard summary & logs, invisible to Owner B.
    let filter = Filter::default();
    let window = Window::new(Range::Days7, crate::manager::now(), None, None).unwrap();
    let summary_a = manager
        .dashboard_summary("owner-a", &filter, &window)
        .await
        .unwrap();
    let summary_b = manager
        .dashboard_summary("owner-b", &filter, &window)
        .await
        .unwrap();
    assert_eq!(summary_a["kpi"]["requests"], 1);
    assert_eq!(summary_b["kpi"]["requests"], 0);

    // 6. Test Call streaming error and fixture recording directly.
    let state = Arc::new(Application {
        auth: crate::auth::Auth::new(manager.config.auth.clone()).unwrap(),
        manager: manager.clone(),
    });
    let slot = state
        .manager
        .relay_runtime
        .try_admit("owner-a", manager.config.relay.max_concurrent_per_owner)
        .unwrap();
    let fail_call = Call {
        admission: Admission {
            state: state.clone(),
            credential: Credential {
                owner: "owner-a".into(),
                key: listed[0].clone(),
            },
            _slot: slot,
        },
        id: "chatcmpl-fail".into(),
        route_id: "user:alpha/alpha-model".into(),
        model: Model {
            provider_id: "user:alpha".into(),
            model: "alpha-model".into(),
            protocol: Some(Protocol::OpenaiCompatible),
        },
        client: Box::new(FixtureClient { fail: true }),
        content: Content {
            epoch: 0,
            subagent: None,
            system: String::new(),
            items: Vec::new(),
            tools: Vec::new(),
            max_output_tokens: 32,
            max_bytes: 1024,
            turn_id: None,
            round: None,
        },
        cancellation: CancellationToken::new(),
        max_frame_bytes: 1024,
        stream: false,
        include_usage: false,
        created: 0,
        used_at_ms: crate::manager::now(),
    };
    let fail_res = fail_call.non_streaming().await.unwrap_err();
    assert_eq!(fail_res.0, StatusCode::BAD_GATEWAY);

    upstream_task.abort();
    manager.close().await.unwrap();
}

#[tokio::test]
async fn relay_reframes_large_fixed_length_json_and_native_sse() {
    use futures_util::StreamExt;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const FRAME_BYTES: usize = 1024;
    let input = Arc::new("输入🐚\n".repeat(32 * 1024));
    let output = Arc::new("\u{01}海\\\"🐚\n".repeat(800_000));
    let argument = Arc::new(json!({"nested": "\u{01}🐚\\\"\n".repeat(2000)}).to_string());
    let attempts = Arc::new(AtomicUsize::new(0));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (wanted, reply, args, seen) = (
        input.clone(),
        output.clone(),
        argument.clone(),
        attempts.clone(),
    );
    let upstream = Router::new().route("/v1/chat/completions", axum_post(move |Json(request): Json<Value>| {
        let (wanted, reply, args, seen) = (wanted.clone(), reply.clone(), args.clone(), seen.clone());
        async move {
            seen.fetch_add(1, Ordering::SeqCst);
            assert_eq!(request["messages"].as_array().unwrap().last().unwrap()["content"].as_str(), Some(wanted.as_str()));
            // Return one ordinary upstream JSON document even though both relay paths
            // consume its transport adapter through the streaming client API.
            Json(json!({"id":"mock","choices":[{"index":0,"message":{
                "role":"assistant", "content": reply.as_str(), "tool_calls":[{
                    "id":"call_0", "type":"function", "function":{"name":"example", "arguments":args.as_str()}
                }]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":1,"completion_tokens":2,"total_tokens":3}}))
        }
    }));
    let upstream_task = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });

    let root = tempfile::tempdir().unwrap();
    let mut config = test_config(root.path());
    config.max_frame_bytes = FRAME_BYTES;
    config.relay.allow_http_loopback = true;
    config.provider.as_mut().unwrap().endpoint = format!("http://{addr}/v1/chat/completions");
    let auth = crate::auth::Auth::new(config.auth.clone()).unwrap();
    let manager = crate::manager::Manager::new(config).await.unwrap();
    let key = manager
        .relay_keys
        .create("owner", Default::default())
        .await
        .unwrap();
    let app = router(Arc::new(Application {
        auth,
        manager: manager.clone(),
    }));
    for stream in [false, true] {
        let request = json!({
            "model": "configured/test-model",
            "stream": stream,
            "stream_options": if stream { json!({"include_usage":true}) } else { Value::Null },
            "messages": [{"role":"user","content":input.as_str()}],
            "tools":[{"type":"function","function":{"name":"example","parameters":{"type":"object"}}}],
        }).to_string();
        assert!(request.len() > 256 * 1024);
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/v1/chat/completions")
                    .header(header::AUTHORIZATION, format!("Bearer {}", key.secret))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::CONTENT_LENGTH, request.len())
                    .body(Body::from(request))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let mut frames = response.into_body().into_data_stream();
        let mut text = String::new();
        let mut arguments = String::new();
        let mut document = Vec::new();
        let mut seen_ids = 0;
        let mut done = false;
        let mut seen_usage = false;
        while let Some(frame) = frames.next().await {
            let frame = frame.unwrap();
            assert!(frame.len() <= FRAME_BYTES);
            if !stream {
                document.extend_from_slice(&frame);
                continue;
            }
            assert!(!done);
            let frame = std::str::from_utf8(&frame).unwrap();
            let data = frame
                .strip_prefix("data: ")
                .unwrap()
                .strip_suffix("\n\n")
                .unwrap();
            if data == "[DONE]" {
                done = true;
                continue;
            }
            let value: Value = serde_json::from_str(data).unwrap();
            assert_eq!(value["model"], "configured/test-model", "{value}");
            if !value["usage"].is_null() {
                assert_eq!(value["usage"]["total_tokens"], 3);
                assert_eq!(value["choices"], json!([]));
                assert!(!seen_usage);
                seen_usage = true;
                continue;
            }
            let delta = &value["choices"][0]["delta"];
            if let Some(part) = delta["content"].as_str() {
                text.push_str(part);
            }
            if let Some(tool) = delta["tool_calls"].get(0) {
                assert_eq!(tool["index"], 0);
                if let Some(id) = tool["id"].as_str() {
                    assert_eq!(id, "call_0");
                    assert_eq!(tool["function"]["name"], "example");
                    seen_ids += 1;
                }
                arguments.push_str(tool["function"]["arguments"].as_str().unwrap());
            }
        }
        if stream {
            assert!(done);
            assert!(seen_usage);
            assert_eq!(seen_ids, 1);
        } else {
            assert!(document.len() > 8 * 1024 * 1024);
            let value: Value = serde_json::from_slice(&document).unwrap();
            let msg = &value["choices"][0]["message"];
            text.push_str(msg["content"].as_str().unwrap());
            arguments.push_str(
                msg["tool_calls"][0]["function"]["arguments"]
                    .as_str()
                    .unwrap(),
            );
        }
        assert_eq!(text, *output);
        assert_eq!(
            serde_json::from_str::<Value>(&arguments).unwrap(),
            serde_json::from_str::<Value>(&argument).unwrap()
        );
    }
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    upstream_task.abort();
    manager.close().await.unwrap();
}

#[test]
fn chat_preserves_large_media_and_catalogs_across_former_local_caps() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use microcrab_generate_transport::ContentItem;
    use microcrab_protocol::{ImageSource, InputPart};

    let data = vec![42; 8 * 1024 * 1024 + 1];
    let mut messages = vec![json!({"role":"user","content":"ordinary message"}); 256];
    messages.push(
        json!({"role":"user","content":[{"type":"image_url","image_url":{
            "url": format!("data:image/png;base64,{}", STANDARD.encode(&data)),
        }}]}),
    );
    let tools: Vec<_> = (0..65)
        .map(|id| json!({"type":"function","function":{"name":format!("tool_{id}")}}))
        .collect();
    let parsed: chat::Chat =
        serde_json::from_value(json!({"messages":messages,"tools":tools})).unwrap();
    let content = parsed.content().unwrap();
    assert_eq!(content.items.len(), 257);
    assert_eq!(content.tools.len(), 65);
    let Some(ContentItem::User { parts, .. }) = content.items.last() else {
        panic!("expected user input");
    };
    assert!(
        matches!(parts.as_slice(), [InputPart::Image { source: ImageSource::Data { data: actual, .. } }] if actual == &data)
    );
}

#[tokio::test]
async fn relay_without_shared_provider_lists_empty_then_serves_owner_provider() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let attempts = Arc::new(AtomicUsize::new(0));
    let seen = attempts.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let upstream = Router::new().route(
        "/v1/chat/completions",
        post(move || {
            let seen = seen.clone();
            async move {
                seen.fetch_add(1, Ordering::SeqCst);
                Json(json!({
                    "id": "mock",
                    "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
                }))
            }
        }),
    );
    let upstream_task = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });

    let root = tempfile::tempdir().unwrap();
    let mut config = test_config(root.path());
    config.provider = None;
    config.provider_catalog = None;
    config.available_models.clear();
    config.relay.allow_http_loopback = true;
    config.relay.allow_user_providers = true;
    let auth = crate::auth::Auth::new(config.auth.clone()).unwrap();
    let manager = crate::manager::Manager::new(config).await.unwrap();
    let key = manager
        .relay_keys
        .create("owner", Default::default())
        .await
        .unwrap();
    let app = router(Arc::new(Application {
        auth,
        manager: manager.clone(),
    }));
    let auth_header = format!("Bearer {}", key.secret);

    let res = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri("/v1/models")
                .header(header::AUTHORIZATION, &auth_header)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 4096).await.unwrap())
            .unwrap();
    assert_eq!(body["data"], json!([]));

    let res = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header(header::AUTHORIZATION, &auth_header)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_vec(&json!({
                        "model": "configured/test-model",
                        "messages": [{"role": "user", "content": "hi"}]
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    assert_eq!(attempts.load(Ordering::SeqCst), 0);

    crate::manager::providers::command(
        &manager,
        "owner",
        "provider.set",
        json!({
            "provider_id": "user:personal",
            "expected_revision": 0,
            "provider": {
                "name": "Personal",
                "protocol": "openai-compatible",
                "auth": "bearer",
                "endpoint": format!("http://{addr}/v1/chat/completions"),
                "timeout_ms": 10000,
                "models": [{"id": "relay-model"}]
            },
            "api_key": "relay-secret"
        }),
    )
    .await
    .unwrap();

    let res = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri("/v1/models")
                .header(header::AUTHORIZATION, &auth_header)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 4096).await.unwrap())
            .unwrap();
    assert_eq!(body["data"][0]["id"], "user:personal/relay-model");

    let res = app
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header(header::AUTHORIZATION, &auth_header)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::to_vec(&json!({
                        "model": "user:personal/relay-model",
                        "messages": [{"role": "user", "content": "hi"}]
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(attempts.load(Ordering::SeqCst), 1);

    upstream_task.abort();
    manager.close().await.unwrap();
}
