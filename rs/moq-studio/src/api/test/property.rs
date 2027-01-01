use super::*;
use proptest::prelude::{any, *};
use proptest::test_runner::TestRunner;
use std::fmt::Write as _;

fn json_value() -> impl Strategy<Value = Value> {
	let leaf = prop_oneof![
		Just(Value::Null),
		any::<bool>().prop_map(Value::from),
		any::<i64>().prop_map(Value::from),
		any::<String>().prop_map(Value::String),
	];
	leaf.prop_recursive(3, 12, 3, |inner| {
		prop_oneof![
			prop::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
			prop::collection::btree_map("[a-z_]{1,8}", inner, 0..4)
				.prop_map(|fields| Value::Object(fields.into_iter().collect())),
		]
	})
}

fn check_error(envelope: &Value, secret: &str) {
	for field in ["code", "message"] {
		assert!(
			envelope["error"][field].as_str().is_some_and(|s| !s.is_empty()),
			"{envelope}"
		);
	}
	assert!(!envelope.to_string().contains(secret));
}

#[test]
fn http_and_websocket_rejections_are_structured_and_private() {
	let runtime = tokio::runtime::Builder::new_current_thread()
		.enable_all()
		.build()
		.unwrap();
	let (engine, _clock) = runtime.block_on(start_manual(Launch::new(Gpu::noop(), Collection::new())));
	let state = ServerState::new(
		engine.clone(),
		ApiConfig {
			api_token: Some("api-token".into()),
			..Default::default()
		},
	);
	let router = build_router(state.clone()).unwrap();
	let targets = [
		("POST", "/scenes", "create_scene", "name"),
		("PATCH", "/scenes/1", "patch_scene", "index"),
		("PATCH", "/show", "patch_show", "width"),
		("PATCH", "/audio/camera", "patch_audio", "gain"),
		("PATCH", "/items/1", "patch_item", "crop"),
	];
	let strategy = (
		prop::sample::select(targets.to_vec()),
		json_value(),
		any::<Vec<u8>>(),
		any::<u64>(),
	);
	let config = ProptestConfig {
		source_file: Some(file!()),
		..Default::default()
	};
	TestRunner::new(config)
		.run(&strategy, |((method, path, op, field), value, raw, nonce)| {
			runtime.block_on(async {
				let secret = format!("private-{nonce:016x}");
				let injected = json!({(field):value, "stream_key":secret, "token":secret});
				let params = match op {
					"patch_item" | "patch_scene" => json!({"id":1, "patch":injected}),
					"patch_audio" => json!({"name":"camera", "patch":injected}),
					_ => injected.clone(),
				};
				let cmd = json!({"type":"cmd","id":"request","op":op,"params":params});
				for (body, malformed) in [
					(raw.clone(), false),
					(serde_json::to_vec(&value).unwrap(), false),
					(serde_json::to_vec(&injected).unwrap(), true),
				] {
					let request = Request::builder()
						.method(method)
						.uri(format!("/api/v1{path}"))
						.header(header::AUTHORIZATION, "Bearer api-token")
						.header(header::CONTENT_TYPE, "application/json")
						.body(Body::from(body))
						.unwrap();
					let response = router.clone().oneshot(request).await.unwrap();
					if malformed {
						assert_eq!(response.status(), StatusCode::BAD_REQUEST);
					}
					if !response.status().is_success() {
						assert!(response.status().is_client_error());
						check_error(&json_body(response).await, &secret);
					}
				}
				for (body, malformed) in [(raw, false), (serde_json::to_vec(&cmd).unwrap(), true)] {
					let ack = ws_dispatch(&state, &body).await;
					if malformed {
						assert_eq!(ack.id, "request");
						assert!(!ack.ok, "accepted an unknown credential field");
					}
					if !ack.ok {
						check_error(&serde_json::to_value(ack).unwrap(), &secret);
					}
				}
			});
			Ok(())
		})
		.unwrap();
	runtime.block_on(engine.shutdown()).unwrap();
}

proptest! {
	#[test]
	fn secret_markers_survive_neither_mixed_case_nor_encoding(
		nonce in any::<u64>(), case in any::<u64>(), escape in any::<u64>(),
		marker in prop::sample::select(vec!["Bearer ", "Bearer   ", "Bearer+", "Bearer\t", "rtmp://example/live/", "rtmps://example/live/",
			"stream_key=", "?token=", "&jwt=", "?secret=", "&key=", "?sig=", "?signature=", "?password=", "?preview_token=", "?publish_token="])
	) {
		let secret = format!("credential-{nonce:016x}");
		let encode = |input: &str| {
			let mut result = String::new();
			for (i, mut b) in input.bytes().enumerate() {
				if case & (1 << i) != 0 {
					b.make_ascii_uppercase();
				}
				if escape & (1 << i) != 0 {
					write!(result, "%{b:02x}").unwrap();
				} else {
					result.push(char::from(b));
				}
			}
			result
		};
		let prefix = encode(marker);
		for token in [secret.clone(), encode(&secret), format!("a%20%26{secret}")] {
			let message = format!("failed {prefix}{token} again");
			let result = redact_text(&message);
			prop_assert_eq!(result.split_whitespace().last(), Some("again"));
			prop_assert!(
				!result.contains(&token) && !result.contains(&secret),
				"{:?}",
				result
			);
		}
	}
}

proptest! {
	// Each example exercises the entire matrix twice, including both add_item routes.
	#![proptest_config(ProptestConfig::with_cases(8))]
	#[test]
	fn conditional_commands_are_atomic(
		salt in any::<u64>(), delta in prop_oneof![Just(1u64), Just(u64::MAX), 1..=u64::MAX],
	) {
		for websocket in [false, true] {
			let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
			runtime.block_on(cas_matrix(websocket, salt, delta));
		}
	}
}

async fn cas_matrix(websocket: bool, salt: u64, delta: u64) {
	let (collection, first, second) = crate::engine::tests::lifecycle_collection();
	let item = collection.top()[0].id().as_u64();
	let first = first.as_u64();
	let second = second.as_u64();
	let (engine, _clock) = start_manual(Launch::new(Gpu::noop(), collection)).await;
	let state = ServerState::new(engine.clone(), ApiConfig::default());
	let client = Client::new(&engine);
	let scene = json!({"name":format!("scene-{salt}")});
	let patch = json!({"name":format!("edit-{salt}")});
	let source = json!({"kind":"broadcast","path":format!("cam-{salt}")});
	let add = json!({"source":"guest","rect":rect(100.)});
	let audio = json!({"gain":0.5});
	let show = json!({"framerate":24});
	for (op, method, path, body, mut params) in [
		("create_scene", "POST", "/scenes".into(), scene.clone(), scene),
		(
			"patch_scene",
			"PATCH",
			format!("/scenes/{first}"),
			patch.clone(),
			json!({"id":first,"patch":patch}),
		),
		(
			"duplicate_scene",
			"POST",
			format!("/scenes/{second}/duplicate"),
			json!({}),
			json!({"id":second}),
		),
		(
			"delete_scene",
			"DELETE",
			format!("/scenes/{second}"),
			Value::Null,
			json!({"id":second}),
		),
		(
			"add_item",
			"POST",
			format!("/scenes/{first}/items"),
			add.clone(),
			json!({"scene":first,"item":add}),
		),
		(
			"add_item",
			"POST",
			"/top/items".into(),
			add.clone(),
			json!({"top":true,"item":add}),
		),
		(
			"patch_item",
			"PATCH",
			format!("/items/{item}"),
			json!({"visible":false}),
			json!({"id":item,"patch":{"visible":false}}),
		),
		(
			"delete_item",
			"DELETE",
			format!("/items/{item}"),
			Value::Null,
			json!({"id":item}),
		),
		(
			"put_source",
			"PUT",
			"/sources/extra".into(),
			source.clone(),
			json!({"name":"extra","source":source}),
		),
		(
			"patch_audio",
			"PATCH",
			"/audio/extra".into(),
			audio.clone(),
			json!({"name":"extra","patch":audio}),
		),
		(
			"delete_source",
			"DELETE",
			"/sources/extra".into(),
			Value::Null,
			json!({"name":"extra"}),
		),
		("patch_show", "PATCH", "/show".into(), show.clone(), show),
	] {
		let before = engine.snapshot().show.clone();
		let revision = before.revision;
		for expected in [revision.wrapping_add(delta), revision] {
			let current = expected == revision;
			if websocket {
				params["expected_revision"] = json!(expected);
				let frame = json!({"type":"cmd","id":op,"op":op,"params":params});
				let ack = ws_dispatch(&state, &serde_json::to_vec(&frame).unwrap()).await;
				assert_eq!(ack.id, op);
				assert_eq!(ack.ok, current, "{ack:?}");
				assert_eq!(ack.revision, current.then_some(revision + 1));
				assert_eq!(ack.error.map(|e| e.code), (!current).then_some("conflict"));
			} else {
				let response = client
					.send(method, &format!("{path}?expected_revision={expected}"), body.clone())
					.await;
				assert_eq!(
					response.status(),
					if current { StatusCode::OK } else { StatusCode::CONFLICT },
					"{op}"
				);
				let reply = json_body(response).await;
				if current {
					assert_eq!(reply.get("state").unwrap_or(&reply)["revision"], revision + 1);
				} else {
					assert_eq!(reply["error"]["code"], "conflict");
				}
			}
			let after = engine.snapshot().show.clone();
			assert_eq!(after.revision, revision + u64::from(current), "{op}");
			assert_eq!(before.collection != after.collection, current, "{op}");
			if !current {
				assert!(Arc::ptr_eq(&before, &after));
			}
		}
	}

	// `unconditional_http_commands_refuse_a_query` covers the HTTP side.
	for (op, mut params) in [
		("take", json!({"id":first})),
		("cut", json!({"id":first})),
		("off_air", json!({"id":first})),
		("undo", json!({})),
		("redo", json!({})),
		("panic", json!({})),
		("play", json!({"name":"guest"})),
		("stop", json!({"name":"guest"})),
		("go_live", json!({"on":false})),
	] {
		params["expected_revision"] = json!(engine.snapshot().show.revision);
		let frame = json!({"type":"cmd","id":op,"op":op,"params":params});
		let ack = ws_dispatch(&state, &serde_json::to_vec(&frame).unwrap()).await;
		assert_eq!(ack.error.map(|e| e.code), Some("invalid_input"), "{op}");
	}
	engine.shutdown().await.unwrap();
}

/// A caller that sends a condition must never have the command run without it.
#[tokio::test]
async fn unconditional_http_commands_refuse_a_query() {
	let (collection, first, _) = crate::engine::tests::lifecycle_collection();
	let first = first.as_u64();
	let (engine, _clock) = start_manual(Launch::new(Gpu::noop(), collection)).await;
	let client = Client::new(&engine);
	let revision = engine.snapshot().show.revision;
	let queries = [
		format!("expected_revision={revision}"),
		format!("expected_revision={}", revision.wrapping_sub(1)),
		format!("expected_revision={revision}&expected_revision={revision}"),
		format!("expected%5Frevision={revision}"),
		"expected_revision=now".into(),
		"expected_revision".into(),
		format!("expected_revison={revision}"),
	];
	for (method, path, body) in [
		("POST", format!("/scenes/{first}/take"), Value::Null),
		("POST", format!("/scenes/{first}/cut"), Value::Null),
		("POST", format!("/scenes/{first}/off-air"), Value::Null),
		("POST", "/sources/guest/play".into(), Value::Null),
		("POST", "/sources/guest/stop".into(), Value::Null),
		("POST", "/undo".into(), Value::Null),
		("POST", "/redo".into(), Value::Null),
		("POST", "/panic".into(), Value::Null),
		("POST", "/live/start".into(), Value::Null),
		("POST", "/live/stop".into(), Value::Null),
		("POST", "/guests/invite".into(), json!({"name":"Alice"})),
		("DELETE", "/guests/invite".into(), Value::Null),
		("DELETE", "/guests/alice".into(), Value::Null),
		("POST", "/destinations".into(), json!({})),
		("PATCH", "/destinations/1".into(), json!({})),
		("DELETE", "/destinations/1".into(), Value::Null),
		("POST", "/recording/start".into(), Value::Null),
		("POST", "/recording/stop".into(), Value::Null),
	] {
		for query in &queries {
			let before = engine.snapshot();
			let response = client.send(method, &format!("{path}?{query}"), body.clone()).await;
			assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{method} {path}?{query}");
			let error = &json_body(response).await["error"];
			assert_eq!(error["code"], "invalid_input");
			assert!(
				error["message"].as_str().unwrap().contains("expected_revision"),
				"{error}"
			);
			let after = engine.snapshot();
			assert!(Arc::ptr_eq(&before.show, &after.show), "{method} {path}?{query}");
			assert_eq!(
				before.ops.ops_revision, after.ops.ops_revision,
				"{method} {path}?{query}"
			);
		}
	}
	// The same commands still run without one.
	for path in [
		format!("/scenes/{first}/take?"),
		format!("/scenes/{first}/cut"),
		"/panic".into(),
	] {
		assert_eq!(
			client.send("POST", &path, Value::Null).await.status(),
			StatusCode::OK,
			"{path}"
		);
	}
	engine.shutdown().await.unwrap();
}

proptest! {
	#[test]
	fn credential_shapes_are_redacted(value in "[^\\s]{1,48}") {
		let secret = format!("private-{value}-end");
		let mut url = url::Url::parse("https://user@example.org").unwrap();
		url.set_password(Some(&secret)).unwrap();
		for (input, expected) in [
			(format!("Basic {secret}"), "[redacted] [redacted]"),
			(format!("Authorization: Bearer {secret}"), "Authorization: [redacted] [redacted]"),
			(url.to_string(), "[redacted]"),
			(format!("?sig={secret}"), "[redacted]"),
		] {
			let output = redact_text(&format!("failed {input} again"));
			prop_assert_eq!(output, format!("failed {expected} again"));
		}
	}
}
