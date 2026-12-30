//! The headless binary exposes its control listener without opening a window.
use std::process::Command;

#[test]
fn prints_control_api_help_without_opening_a_window() {
	let output = Command::new(env!("CARGO_BIN_EXE_moq-studio"))
		.arg("--help")
		.output()
		.unwrap();
	assert!(output.status.success());
	let help = String::from_utf8(output.stdout).unwrap();
	assert!(help.contains("--listen"));
	assert!(help.contains("This software is based in part on the work of the Independent JPEG Group."));
}

/// The control API answers while the relay for remote sources never does.
#[test]
#[ignore = "requires software Vulkan; run by just render-sw"]
fn serves_the_api_while_the_relay_is_unreachable() {
	use std::io::{BufRead, BufReader, Read, Write};

	// Holds the port and never answers.
	let relay = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
	let mut studio = Command::new(env!("CARGO_BIN_EXE_moq-studio"))
		.env("MOQ_STUDIO_TOKEN", "a+b&c#d")
		.args(["--listen", "127.0.0.1:0", "--relay"])
		.arg(format!("https://{}/show", relay.local_addr().unwrap()))
		.stdout(std::process::Stdio::piped())
		.spawn()
		.unwrap();
	let ready = BufReader::new(studio.stdout.take().unwrap())
		.lines()
		.map_while(Result::ok)
		.find_map(|line| Some(line.split_once("ready at http://")?.1.to_owned()));
	let answer = ready
		.as_deref()
		.and_then(|url| url.strip_suffix("/#token=a%2Bb%26c%23d"))
		.map(|addr| {
			let mut api = std::net::TcpStream::connect(addr).unwrap();
			write!(
				api,
				"GET /api/v1/health HTTP/1.1\r\nHost: studio\r\nConnection: close\r\n\r\n"
			)
			.unwrap();
			let mut answer = String::new();
			api.read_to_string(&mut answer).unwrap();
			answer
		});
	studio.kill().unwrap();
	studio.wait().unwrap();
	let answer = answer.expect("the studio prints a URL with the encoded token in the fragment");
	assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
}
