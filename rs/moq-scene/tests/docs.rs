use std::fs;
use std::path::{Path, PathBuf};

use moq_scene::Collection;

#[test]
fn documented_scene_examples_parse_and_validate() {
	let root = repository_root();
	let mut paths = vec![root.join("README.md")];
	let docs = root.join("doc");
	if docs.is_dir() {
		collect_markdown(&docs, &mut paths);
	}
	paths.sort();

	let mut examples = 0;
	for path in paths {
		let text = fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
		for (line, ignored, toml) in fenced_toml(&text, &path) {
			if ignored {
				continue;
			}
			examples += 1;
			let collection = Collection::from_toml(&toml)
				.unwrap_or_else(|error| panic!("{}:{line}: {error}\n{toml}", path.display()));
			collection
				.validate()
				.unwrap_or_else(|error| panic!("{}:{line}: {error}\n{toml}", path.display()));
		}
	}
	assert!(examples > 0, "no documented scene examples found");
}

fn repository_root() -> PathBuf {
	let mut directory = std::env::current_dir().expect("current directory");
	loop {
		if directory.join("README.md").is_file() && directory.join("rs/moq-scene").is_dir() {
			return directory;
		}
		assert!(directory.pop(), "could not find the repository root");
	}
}

fn collect_markdown(directory: &Path, paths: &mut Vec<PathBuf>) {
	let mut entries: Vec<_> = fs::read_dir(directory)
		.unwrap_or_else(|error| panic!("{}: {error}", directory.display()))
		.map(|entry| entry.unwrap().path())
		.collect();
	entries.sort();
	for path in entries {
		if path.is_dir() {
			collect_markdown(&path, paths);
		} else if path.extension().is_some_and(|extension| extension == "md") {
			paths.push(path);
		}
	}
}

fn fenced_toml(text: &str, path: &Path) -> Vec<(usize, bool, String)> {
	let mut current: Option<(usize, bool, String)> = None;
	let mut examples = Vec::new();
	for (index, line) in text.lines().enumerate() {
		let trimmed = line.trim();
		if let Some(info) = trimmed.strip_prefix("```") {
			if let Some((line, ignored, body)) = current.take() {
				examples.push((line, ignored, body));
				continue;
			}
			let tags: Vec<_> = info
				.split(|character: char| character == ',' || character.is_ascii_whitespace())
				.filter(|tag| !tag.is_empty())
				.collect();
			if tags.first() == Some(&"toml") {
				current = Some((index + 2, tags.contains(&"ignore"), String::new()));
			}
		} else if let Some((_, _, body)) = current.as_mut() {
			body.push_str(line);
			body.push('\n');
		}
	}
	if current.is_some() {
		panic!("{}: unclosed TOML fence", path.display());
	}
	examples
}
