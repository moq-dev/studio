//! Share the Mixer's operation set between the docs and real-server tests.
use std::collections::BTreeSet;

pub fn client(source: &str) -> BTreeSet<&str> {
	let mut commands = BTreeSet::new();
	for (at, key) in source.match_indices("op:") {
		// Ignore other keys such as `top` and the `op: string` type annotations.
		if source[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_') {
			continue;
		}
		let value = source[at + key.len()..].trim_start();
		if value.starts_with("string,") || value.starts_with("string;") {
			continue;
		}
		// Computed operations would silently evade the real-server coverage check.
		let literal = value
			.strip_prefix('"')
			.expect("declare each Mixer op as a string literal");
		let (op, rest) = literal.split_once('"').expect("closed op literal");
		assert!(
			rest.trim_start().starts_with([',', '}']),
			"computed Mixer op after {op:?}"
		);
		commands.insert(op);
	}
	assert!(!commands.is_empty(), "the TypeScript client has no WebSocket commands");
	commands
}
