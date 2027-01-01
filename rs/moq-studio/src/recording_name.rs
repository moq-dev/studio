//! One portable filename per program segment.
use kio::clock::Wall;

/// Leave room for the UTC timestamp, the largest u32 collision suffix and
/// extension within a 255-byte filesystem component.
pub fn stem(show: &str, at: Wall) -> String {
	const SHOW_BYTES: usize = 255 - "-2026-11-03T12-00-00Z-4294967295.mp4".len();
	let safe: String = show
		.chars()
		.map(|c| {
			if c.is_control() || r#"\/:*?"<>|"#.contains(c) {
				'_'
			} else {
				c
			}
		})
		.collect();
	let safe = safe[..safe.floor_char_boundary(SHOW_BYTES)].trim_matches([' ', '.']);
	let show = if safe.is_empty() { "show" } else { safe };
	let stamp = humantime::format_rfc3339_seconds(at.into())
		.to_string()
		.replace(':', "-");
	format!("{show}-{stamp}")
}

pub fn segment(stem: &str, number: u32) -> String {
	if number == 1 {
		format!("{stem}.mp4")
	} else {
		format!("{stem}-{number}.mp4")
	}
}

#[cfg(test)]
mod test;
