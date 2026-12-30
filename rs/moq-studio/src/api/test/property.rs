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
