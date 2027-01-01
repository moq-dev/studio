//! Contracts between the control surface and the documentation that describes it.
//!
//! These checks intentionally read the source files instead of maintaining a
//! second list of routes. A route or command added to the server must be
//! documented in the same change, and links in that documentation must remain
//! usable from a checkout.

#[path = "support/commands.rs"]
mod commands;
#[path = "support/timers.rs"]
mod timers;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[test]
fn cli_flags_are_documented_in_readme() {
	let output = Command::new(env!("CARGO_BIN_EXE_moq-studio"))
		.arg("--help")
		.output()
		.expect("run moq-studio --help");
	assert!(
		output.status.success(),
		"--help failed: {}",
		String::from_utf8_lossy(&output.stderr)
	);
	let help = String::from_utf8(output.stdout).expect("help is UTF-8");
	let readme = read("README.md");
	let help_flags = flags(&help);
	let readme_flags = flags(&readme);
	assert!(!help_flags.is_empty(), "--help did not print any flags");
	for flag in &help_flags {
		assert!(
			readme_flags.contains(flag),
			"{flag} is printed by --help but missing from README.md"
		);
	}

	let startup = section(&readme, "Startup options");
	for flag in flags(startup) {
		assert!(
			help_flags.contains(&flag),
			"README.md documents {flag}, but --help does not print it"
		);
	}
}

#[test]
fn api_routes_and_commands_are_documented() {
	let root = repository_root();
	let mut routes = BTreeSet::new();
	let mut sources = vec![root.join("rs/moq-studio/src/api.rs")];
	collect_rust(&root.join("rs/moq-studio/src/api"), &mut sources);
	for path in sources {
		let source = fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
		for path in quoted_route_paths(&source) {
			if path == "/" || path.starts_with("/join") || path.contains("{*path}") {
				continue;
			}
			routes.insert(if path.starts_with("/api/") {
				path
			} else {
				format!("/api/v1{path}")
			});
		}
	}
	// PREVIEW_PATH is a named constant because it is also used by the MoQ
	// handler, so it does not appear in a `.route("...")` call.
	routes.insert("/api/v1/moq".to_owned());

	let api_doc = read("doc/api.md");
	let documented_routes = api_doc
		.split_ascii_whitespace()
		.map(|token| token.trim_matches(|character: char| "`|(),.;".contains(character)))
		.filter(|token| token.starts_with("/api/v1/"))
		.map(normalize_route)
		.collect::<BTreeSet<_>>();
	for route in routes {
		let route = normalize_route(&route);
		assert!(
			documented_routes.contains(&route),
			"API route {route} is missing from doc/api.md"
		);
	}

	let api_source = read("rs/moq-studio/src/api.rs");
	let command_start = api_source.find("async fn ws_command").expect("ws_command");
	let command_end = api_source[command_start..]
		.find("#[derive(Debug, Serialize)]\nstruct WsState")
		.map(|offset| command_start + offset)
		.expect("end of ws_command");
	let commands = api_source[command_start..command_end]
		.lines()
		.map(str::trim)
		.filter(|line| line.contains("=>"))
		.filter_map(|line| line.strip_prefix('"'))
		.filter_map(|line| line.split_once('"').map(|(command, _)| command))
		.filter(|command| *command != "_")
		.collect::<BTreeSet<_>>();
	assert!(!commands.is_empty(), "no WebSocket commands found in api.rs");
	let command_doc = api_doc
		.split_once("### WebSocket commands")
		.map(|(_, text)| text.split_once("\n## ").map_or(text, |(text, _)| text))
		.expect("WebSocket command documentation section");
	for command in commands {
		assert!(
			command_doc
				.lines()
				.any(|line| line.split('`').any(|token| token == command)),
			"WebSocket command {command:?} is missing from doc/api.md"
		);
	}
}

#[test]
fn typescript_websocket_commands_are_server_commands() {
	let source = read("rs/moq-studio/src/api.rs");
	let command_start = source.find("async fn ws_command").expect("ws_command");
	let command_end = source[command_start..]
		.find("#[derive(Debug, Serialize)]\nstruct WsState")
		.map(|offset| command_start + offset)
		.expect("end of ws_command");
	let rust_commands = source[command_start..command_end]
		.lines()
		.map(str::trim)
		.filter(|line| line.contains("=>"))
		.filter_map(|line| line.strip_prefix('"'))
		.filter_map(|line| line.split_once('"').map(|(command, _)| command))
		.filter(|command| *command != "_")
		.collect::<BTreeSet<_>>();
	let typescript = read("js/studio/src/api.ts");
	let client = commands::client(&typescript);
	for &command in &client {
		assert!(
			rust_commands.contains(command),
			"TypeScript sends unknown WebSocket command {command:?}"
		);
	}

	let fake = read("js/studio/src/producer/fake.ts");
	let (_, rpc) = fake.split_once("switch (op)").expect("fake RPC switch");
	let (cases, _) = rpc.split_once("default:").expect("fake RPC default");
	for case in cases.split("case ").skip(1) {
		let (command, _) = case
			.trim_start()
			.strip_prefix('"')
			.expect("fake op literal")
			.split_once("\":")
			.expect("closed fake op literal");
		assert!(client.contains(command), "fake-only WebSocket command {command:?}");
	}
	for path in ["path: \"clip.mp4\"", "path: \"logo.png\""] {
		assert!(fake.contains(path), "the fake fixture is missing {path}");
	}
	assert!(!fake.contains("path: \"/clip.mp4\"") && !fake.contains("path: \"/logo.png\""));
}

#[test]
fn documented_markdown_links_resolve() {
	let root = repository_root();
	let mut files = vec!["README.md", "VISION.md", "AGENTS.md", "CONTRIBUTING.md", "REVIEW.md"]
		.into_iter()
		.map(PathBuf::from)
		.collect::<Vec<_>>();
	collect_markdown(&root.join("doc"), &mut files, &root);
	for relative in files {
		let path = root.join(&relative);
		let text = fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
		for target in markdown_targets(&text) {
			if target.is_empty() || target.contains("://") || target.starts_with("mailto:") {
				continue;
			}
			let (file, anchor) = target
				.split_once('#')
				.map_or((target.as_str(), None), |(file, anchor)| (file, Some(anchor)));
			let destination = if file.starts_with('/') {
				root.join(file.trim_start_matches('/'))
			} else if file.is_empty() {
				root.join(&relative)
			} else {
				root.join(&relative).parent().unwrap().join(file)
			};
			let heading_path = if destination.is_dir() {
				destination.join("README.md")
			} else {
				destination.clone()
			};
			assert!(
				destination.is_file() || (destination.is_dir() && anchor.is_none()),
				"{} links to missing {}",
				relative.display(),
				target
			);
			if let Some(anchor) = anchor.filter(|anchor| !anchor.is_empty()) {
				let headings = headings(&heading_path);
				assert!(
					headings.contains(anchor),
					"{} links to missing heading #{} in {}",
					relative.display(),
					anchor,
					destination.display()
				);
			}
		}
	}
}

fn repository_root() -> PathBuf {
	Path::new(env!("CARGO_MANIFEST_DIR"))
		.parent()
		.unwrap()
		.parent()
		.unwrap()
		.to_path_buf()
}

fn read(relative: &str) -> String {
	let path = repository_root().join(relative);
	fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn flags(text: &str) -> BTreeSet<String> {
	text.split(|character: char| character.is_whitespace() || matches!(character, '`' | ',' | ')' | '(' | '|'))
		.map(|token| token.trim_matches(|character: char| "[];".contains(character)))
		.filter_map(|token| token.split('=').next())
		.filter(|token| token.starts_with("--") && token.len() > 2 && token[2..].chars().any(char::is_alphabetic))
		.map(str::to_owned)
		.collect()
}

fn section<'a>(text: &'a str, title: &str) -> &'a str {
	let heading = format!("## {title}");
	let start = text.find(&heading).map_or("", |offset| &text[offset..]);
	start.find("\n## ").map_or(start, |end| &start[..end])
}

fn quoted_route_paths(source: &str) -> impl Iterator<Item = String> + '_ {
	source.match_indices(".route(\"").filter_map(|(start, _)| {
		let path = &source[start + ".route(\"".len()..];
		let end = path.find('"')?;
		Some(path[..end].to_owned())
	})
}

fn normalize_route(route: &str) -> String {
	let mut normalized = String::new();
	let mut rest = route;
	while let Some(start) = rest.find('{') {
		normalized.push_str(&rest[..start]);
		let Some(end) = rest[start..].find('}') else {
			normalized.push_str(&rest[start..]);
			return normalized;
		};
		normalized.push_str("{}");
		rest = &rest[start + end + 1..];
	}
	normalized.push_str(rest);
	normalized
}

fn collect_markdown(directory: &Path, files: &mut Vec<PathBuf>, root: &Path) {
	let mut entries = fs::read_dir(directory)
		.unwrap_or_else(|error| panic!("{}: {error}", directory.display()))
		.map(|entry| entry.unwrap().path())
		.collect::<Vec<_>>();
	entries.sort();
	for path in entries {
		if path.is_dir() {
			collect_markdown(&path, files, root);
		} else if path.extension().is_some_and(|extension| extension == "md") {
			files.push(path.strip_prefix(root).unwrap().to_path_buf());
		}
	}
}

fn collect_rust(directory: &Path, files: &mut Vec<PathBuf>) {
	let mut entries = fs::read_dir(directory)
		.unwrap_or_else(|error| panic!("{}: {error}", directory.display()))
		.map(|entry| entry.unwrap().path())
		.collect::<Vec<_>>();
	entries.sort();
	for path in entries {
		if matches!(path.file_stem().and_then(|name| name.to_str()), Some("test" | "tests")) {
			continue;
		}
		if path.is_dir() {
			collect_rust(&path, files);
		} else if path.extension().is_some_and(|extension| extension == "rs") {
			files.push(path);
		}
	}
}

fn markdown_targets(text: &str) -> Vec<String> {
	let mut clean = String::with_capacity(text.len());
	let mut fenced = false;
	for line in text.lines() {
		if line.trim_start().starts_with("```") {
			fenced = !fenced;
		} else if !fenced {
			clean.push_str(line);
			clean.push('\n');
		}
	}
	clean
		.match_indices("](")
		.filter_map(|(start, _)| {
			let target = &clean[start + 2..];
			let end = target.find(')')?;
			let target = target[..end].trim();
			let target = target
				.strip_prefix('<')
				.and_then(|value| value.strip_suffix('>'))
				.unwrap_or(target);
			Some(target.split_ascii_whitespace().next().unwrap_or_default().to_owned())
		})
		.collect()
}

fn headings(path: &Path) -> BTreeSet<String> {
	let mut seen = BTreeMap::<String, usize>::new();
	let mut result = BTreeSet::new();
	let mut fenced = false;
	for line in fs::read_to_string(path).unwrap().lines() {
		if line.trim_start().starts_with("```") {
			fenced = !fenced;
			continue;
		}
		if fenced {
			continue;
		}
		let Some(title) = line
			.strip_prefix('#')
			.and_then(|line| line.strip_prefix('#').or(Some(line)))
		else {
			continue;
		};
		let title = title.trim_start_matches('#').trim();
		if title.is_empty() {
			continue;
		}
		let base = slug(title);
		let count = seen.entry(base.clone()).or_insert(0);
		let anchor = if *count == 0 {
			base
		} else {
			format!("{}-{}", base, *count)
		};
		*count += 1;
		result.insert(anchor);
	}
	result
}

fn slug(title: &str) -> String {
	let mut result = String::new();
	for character in title.chars().flat_map(char::to_lowercase) {
		if character.is_alphanumeric() || character == '_' {
			result.push(character);
		} else if character.is_whitespace() || character == '-' {
			result.push('-');
		}
	}
	result.trim_matches('-').to_owned()
}
