/**
 * The top bar: what the whole show is doing, and the controls that act on all of it.
 *
 * @module
 */

import { type Effect, type Getter, Signal } from "@moq/signals";
import { h, icon, iconButton, keyed, popover } from "./dom.ts";
import { follow, number, select } from "./fields.ts";
import { basename, type Canvas, type Destination, diagnose, type Encode, recording, type Show } from "./state.ts";
import type { Studio } from "./studio.ts";

export function topbar(effect: Effect, studio: Studio, disconnect: () => void): HTMLElement {
	const { mixer } = studio;
	const link = h("span", { class: "link" });
	effect.run((effect) => {
		const status = effect.get(mixer.status);
		link.dataset.status = status;
		link.textContent =
			status === "connected" ? mixer.target.url.host : status === "connecting" ? "Connecting" : "Reconnecting";
		link.title = effect.get(mixer.error)?.message ?? `Mixer at ${mixer.target.url.href}`;
	});

	const undo = iconButton("undo", "Undo", () => studio.act("undo", mixer.undo()));
	const redo = iconButton("redo", "Redo", () => studio.act("redo", mixer.redo()));
	effect.run((effect) => {
		const show = effect.get(mixer.show);
		undo.disabled = !show?.undo;
		redo.disabled = !show?.redo;
		undo.title = show?.undo ? `Undo: ${show.undo}` : "Nothing to undo";
		redo.title = show?.redo ? `Redo: ${show.redo}` : "Nothing to redo";
	});

	const live = h("button", { type: "button", class: "live" }, h("span", { class: "lamp" }), h("span"));
	live.addEventListener("click", () => {
		const on = mixer.live.peek() === "off";
		const show = mixer.show.peek();
		if (on && show && !show.destinations.some((destination) => destination.enabled)) {
			studio.notify("No destination is on, so only the mixer’s relay gets the stream.", "good");
		}
		studio.act(on ? "go live" : "end the stream", mixer.goLive(on));
	});
	effect.run((effect) => {
		const state = effect.get(mixer.live);
		live.dataset.state = state;
		live.disabled = state === "ending";
		const label = { off: "Go Live", starting: "Starting…", live: "End Stream", ending: "Ending…" }[state];
		(live.lastChild as HTMLElement).textContent = label;
		live.title =
			state === "off" ? "Send the program to the relay and every destination" : "End the stream everywhere";
	});

	const rec = h("button", { type: "button", class: "rec" }, h("span", { class: "lamp" }), "REC");
	rec.addEventListener("click", () => {
		const show = mixer.show.peek();
		if (show) studio.act("change the recording", mixer.record(!recording(show)));
	});
	let before: boolean | undefined;
	effect.run((effect) => {
		const show = effect.get(mixer.show);
		if (!show) return;
		const on = recording(show);
		rec.setAttribute("aria-pressed", String(on));
		rec.disabled = on && (show.recording?.stopping ?? false);
		rec.title = on ? "Stop recording" : "Record the program on the mixer";
		if (before && !on) {
			for (const { path, finished } of show.recording?.files ?? []) {
				if (typeof finished === "object" && finished)
					studio.notify(`Recording stopped early: ${finished.failed}`);
				else if (finished === "saved") studio.notify(`Saved ${path}`, "good");
			}
		}
		before = on;
	});

	const panic = h("button", { type: "button", class: "panic" }, icon("alert"), "Panic");
	panic.title = "Mute everyone, hide every top layer, and cut to blank";
	panic.addEventListener("click", () => studio.act("panic", mixer.panic()));

	const outputs = h("button", { type: "button", class: "ghost" }, icon("output"), h("span"));
	const outputsPanel = destinations(effect, studio);
	popover(outputs, outputsPanel);
	effect.run((effect) => {
		const all = effect.get(mixer.show)?.destinations ?? [];
		const on = all.filter((destination) => destination.enabled).length;
		(outputs.lastChild as HTMLElement).textContent =
			all.length === 0 ? "Destinations" : `Destinations ${on}/${all.length}`;
		outputs.classList.toggle(
			"failing",
			all.some((destination) => destination.enabled && destination.error),
		);
	});

	const settings = h(
		"button",
		{ type: "button", class: "ghost", title: "Show settings", "aria-label": "Show settings" },
		icon("settings"),
	);
	const settingsPanel = showSettings(effect, studio, disconnect);
	popover(settings, settingsPanel);

	const health = h(
		"button",
		{ type: "button", class: "ghost health", "aria-label": "Health" },
		icon("health"),
		h("span"),
	);
	const healthPanel = healthDetails(effect, studio);
	popover(health, healthPanel);
	effect.run((effect) => {
		const { level, reason } = diagnose(effect.get(mixer.health), effect.get(mixer.show)?.collection.canvas);
		health.dataset.level = level;
		health.title = reason;
		(health.lastChild as HTMLElement).textContent = level === "good" ? "" : "Check";
	});

	return h(
		"header",
		{ class: "topbar" },
		h("span", { class: "brand" }, "MoQ Studio"),
		link,
		h("span", { class: "divider" }),
		undo,
		redo,
		h("span", { class: "spacer" }),
		health,
		healthPanel,
		settings,
		settingsPanel,
		outputs,
		outputsPanel,
		rec,
		live,
		panic,
	);
}

const CODECS = [
	["h264", "H.264"],
	["h265", "H.265"],
	["av1", "AV1"],
] as const;

/** A few pictures and the bitrates streaming services ask for them. */
const QUALITIES = [
	{ lines: 1080, framerate: 60, bitrate: 6000 },
	{ lines: 1080, framerate: 30, bitrate: 4500 },
	{ lines: 720, framerate: 60, bitrate: 4500 },
	{ lines: 720, framerate: 30, bitrate: 3000 },
] as const;

type Quality = Pick<Encode, "lines" | "framerate" | "bitrate">;

const qualityKey = ({ lines, framerate, bitrate }: Quality) => `${lines}/${framerate}/${bitrate}`;
const qualityLabel = ({ lines, framerate, bitrate }: Quality) =>
	`${lines}p${framerate} · ${(bitrate / 1000).toFixed(1)} Mb/s`;

/** The presets, and `current` if it is none of them. */
function qualities(current: Quality): (readonly [string, string])[] {
	const presets = QUALITIES.map((quality) => [qualityKey(quality), qualityLabel(quality)] as const);
	return presets.some(([key]) => key === qualityKey(current))
		? presets
		: [[qualityKey(current), qualityLabel(current)], ...presets];
}

/** The best preset `canvas` fills, since scaling a picture up only spends bitrate. */
function native(canvas: Canvas | undefined): Quality {
	if (!canvas) return QUALITIES[0];
	const lines = Math.min(canvas.width, canvas.height);
	return QUALITIES.find((it) => it.lines <= lines && it.framerate <= canvas.framerate) ?? QUALITIES[3];
}

function quality(key: string): Quality {
	const [lines, framerate, bitrate] = key.split("/").map(Number);
	return { lines, framerate, bitrate };
}

const AUDIO = [
	["opus", "Opus"],
	["aac", "AAC"],
] as const;

function destinations(effect: Effect, studio: Studio): HTMLElement {
	const { mixer } = studio;
	const list = h("div", { class: "destinations" });
	const all = (effect: Effect) => effect.get(mixer.show)?.destinations ?? [];
	keyed(
		effect,
		list,
		all,
		(destination) => destination.id,
		(effect, destination) => output(effect, studio, destination),
	);
	const empty = h("p", { class: "empty" }, "Add an RTMP or WHIP server to stream to it as well as the relay.");
	effect.run((effect) => {
		empty.hidden = all(effect).length > 0;
	});
	return h("div", { class: "wide" }, h("h2", {}, "Destinations"), list, empty, newOutput(effect, studio));
}

function output(effect: Effect, studio: Studio, destination: Getter<Destination>): HTMLElement {
	const { mixer } = studio;
	const { id, kind } = destination.peek();
	const patch = (what: string, change: Parameters<typeof mixer.patchDestination>[1]) =>
		studio.attempt(what, mixer.patchDestination(id, change));
	const encode = (change: Partial<Encode>) =>
		patch("change the quality", { encode: { ...destination.peek().encode, ...change } });

	const on = h("input", { type: "checkbox", role: "switch", class: "switch" });
	const switched = follow(
		effect,
		on,
		(effect) => effect.get(destination).enabled,
		(enabled) => {
			on.checked = enabled;
		},
	);
	on.addEventListener("change", () => switched(patch("switch the destination", { enabled: on.checked })));
	const title = h("strong");
	const where = h("span", { class: "hint" });
	const state = h("span", { class: "chip" });
	const problem = h("p", { class: "error" });
	effect.run((effect) => {
		const { name, url, state: condition, error } = effect.get(destination);
		on.setAttribute("aria-label", `Stream to ${name}`);
		title.textContent = name;
		where.textContent = url ?? "Address kept private";
		state.textContent = condition;
		state.dataset.state = error ? "failed" : condition;
		problem.textContent = error ?? "";
		problem.hidden = !error;
	});
	return h(
		"article",
		{ class: "destination" },
		h(
			"header",
			{},
			on,
			h("div", { class: "destination-name" }, title, where),
			state,
			iconButton("trash", "Remove", () => studio.act("remove the destination", mixer.removeDestination(id)), {
				class: "danger",
			}),
		),
		problem,
		h(
			"details",
			{},
			h("summary", {}, "Quality"),
			select(
				effect,
				"Picture",
				(effect) => qualities(effect.get(destination).encode),
				(effect) => qualityKey(effect.get(destination).encode),
				(key) => encode(quality(key)),
			),
			select<Encode["codec"]>(
				effect,
				"Video",
				() => CODECS,
				(effect) => effect.get(destination).encode.codec,
				(codec) => encode({ codec }),
			),
			// WHIP takes Opus alone.
			kind === "rtmp"
				? select<Destination["audio"]>(
						effect,
						"Audio",
						() => AUDIO,
						(effect) => effect.get(destination).audio,
						(audio) => patch("change the audio", { audio }),
					)
				: undefined,
		),
	);
}

function newOutput(effect: Effect, studio: Studio): HTMLElement {
	const kind = new Signal<Destination["kind"]>("rtmp");
	// Until one is picked, the best the canvas fills.
	const picked = new Signal<string | undefined>(undefined);
	const picture = effect.computed(
		(effect) => effect.get(picked) ?? qualityKey(native(effect.get(studio.mixer.show)?.collection.canvas)),
	);
	const codec = new Signal<Encode["codec"]>("h264");
	// Every RTMP service takes AAC, and few take Opus.
	const audio = new Signal<Destination["audio"]>("aac");

	const url = h("input", { type: "url", required: true, "aria-label": "Address", autocomplete: "off" });
	const key = h("input", {
		type: "password",
		placeholder: "Stream key",
		"aria-label": "Stream key",
		autocomplete: "off",
	});
	const name = h("input", { type: "text", placeholder: "Name (optional)", "aria-label": "Name" });
	const sound = select<Destination["audio"]>(
		effect,
		"Audio",
		() => AUDIO,
		(effect) => effect.get(audio),
		(value) => audio.set(value),
	);
	effect.run((effect) => {
		const rtmp = effect.get(kind) === "rtmp";
		url.placeholder = rtmp ? "rtmps://live.example.com/app" : "https://example.com/whip/token";
		key.hidden = !rtmp;
		sound.hidden = !rtmp;
	});

	const form = h(
		"form",
		{ class: "entry" },
		h("h3", {}, "Add a destination"),
		select<Destination["kind"]>(
			effect,
			"Protocol",
			() => [
				["rtmp", "RTMP or RTMPS"],
				["whip", "WHIP"],
			],
			(effect) => effect.get(kind),
			(value) => kind.set(value),
		),
		url,
		key,
		name,
		select(
			effect,
			"Picture",
			() => qualities(QUALITIES[0]),
			(effect) => effect.get(picture) ?? qualityKey(QUALITIES[0]),
			(value) => picked.set(value),
		),
		select<Encode["codec"]>(
			effect,
			"Video",
			() => CODECS,
			(effect) => effect.get(codec),
			(value) => codec.set(value),
		),
		sound,
		h("button", { type: "submit", class: "primary" }, "Add destination"),
	);
	form.addEventListener("submit", (event) => {
		event.preventDefault();
		const address = url.value.trim();
		const rtmp = kind.peek() === "rtmp";
		if (rtmp ? !/^rtmps?:\/\//.test(address) : !/^https?:\/\//.test(address)) {
			studio.notify(
				rtmp ? "An RTMP address starts with rtmp:// or rtmps://." : "A WHIP address starts with https://.",
			);
			return;
		}
		const adding = studio.mixer
			.addDestination({
				kind: kind.peek(),
				url: address,
				stream_key: rtmp ? key.value.trim() || undefined : undefined,
				name: name.value.trim() || undefined,
				audio: rtmp ? audio.peek() : "opus",
				encode: { ...quality(picture.peek() ?? qualityKey(QUALITIES[0])), codec: codec.peek() },
			})
			.then(() => {
				// The choices stay, since the next server often takes the same ones.
				for (const input of [url, key, name]) input.value = "";
			});
		studio.act("add the destination", adding, "Check its address and stream key.");
	});
	return form;
}

const SIZES = [
	["1920x1080", "1080p"],
	["1280x720", "720p"],
	["2560x1440", "1440p"],
	["3840x2160", "4K"],
	["1080x1920", "Vertical 1080p"],
	["720x1280", "Vertical 720p"],
	["1080x1080", "Square"],
] as const;
const RATES = [24, 25, 30, 50, 60];

function showSettings(effect: Effect, studio: Studio, disconnect: () => void): HTMLElement {
	const { mixer } = studio;
	const canvas = (effect: Effect): Canvas =>
		effect.get(mixer.show)?.collection.canvas ?? { width: 1920, height: 1080, framerate: 30 };
	const patch = (change: Partial<Canvas>) => studio.attempt("change the canvas", mixer.patchShow(change));
	const even = (value: number) => Math.max(2, Math.round(value / 2) * 2);
	const custom = ({ width, height }: Canvas) => `${width}x${height}`;

	const fields = h(
		"fieldset",
		{},
		select<string>(
			effect,
			"Canvas",
			(effect) => {
				const size = canvas(effect);
				const known = SIZES.some(([value]) => value === custom(size));
				return known ? SIZES : [[custom(size), "Custom"], ...SIZES];
			},
			(effect) => custom(canvas(effect)),
			(value) => {
				const [width, height] = value.split("x").map(Number);
				return patch({ width, height });
			},
		),
		h(
			"div",
			{ class: "grid" },
			number(
				effect,
				{ label: "W", min: 2, max: 8192, step: 2 },
				(effect) => canvas(effect).width,
				(width) => patch({ width: even(width) }),
			),
			number(
				effect,
				{ label: "H", min: 2, max: 8192, step: 2 },
				(effect) => canvas(effect).height,
				(height) => patch({ height: even(height) }),
			),
		),
		select<string>(
			effect,
			"Frame rate",
			(effect) => {
				const { framerate } = canvas(effect);
				const rates = RATES.includes(framerate) ? RATES : [...RATES, framerate].sort((a, b) => a - b);
				return rates.map((rate) => [String(rate), `${rate} fps`]);
			},
			(effect) => String(canvas(effect).framerate),
			(rate) => patch({ framerate: Number(rate) }),
		),
	);
	const note = h("p", { class: "hint" });
	effect.run((effect) => {
		const live = effect.get(mixer.live) !== "off";
		fields.disabled = live;
		note.textContent = live
			? "End the stream to change the canvas."
			: "Layers keep their place in pixels when the canvas changes.";
	});
	const leave = h("button", { type: "button", class: "ghost" }, "Disconnect from this mixer");
	leave.addEventListener("click", disconnect);
	return h("div", {}, h("h2", {}, "Show settings"), fields, note, leave);
}

function healthDetails(effect: Effect, studio: Studio): HTMLElement {
	const { mixer } = studio;
	const summary = h("p", {});
	const values = h("dl", { class: "stats" });
	const stat = (label: string, read: (effect: Effect) => string) => {
		const value = h("dd");
		effect.run((effect) => {
			value.textContent = read(effect);
		});
		values.append(h("dt", {}, label), value);
	};
	effect.run((effect) => {
		const { level, reason } = diagnose(effect.get(mixer.health), effect.get(mixer.show)?.collection.canvas);
		summary.textContent = reason;
		summary.className = level === "bad" ? "error" : "hint";
	});
	stat("Frame time", (effect) => {
		const micros = effect.get(mixer.health)?.frame_time_us;
		const rate = effect.get(mixer.show)?.collection.canvas.framerate;
		return micros == null || !rate ? "—" : `${(micros / 1000).toFixed(1)} of ${(1000 / rate).toFixed(1)} ms`;
	});
	stat("Encoded frames", (effect) => `${effect.get(mixer.health)?.encoder_load ?? 0} a second`);
	stat("GPU copies", (effect) => (effect.get(mixer.health)?.gpu_copies ?? 0).toLocaleString());

	const problems = h("ul", { class: "problems" });
	const failing = (effect: Effect) =>
		Object.entries(effect.get(mixer.conditions)).filter(([, { status }]) => status === "failed");
	keyed(
		effect,
		problems,
		failing,
		([name]) => name,
		(effect, entry) => {
			const row = h("li", { class: "error" });
			effect.run((effect) => {
				const [name, { error }] = effect.get(entry);
				row.textContent = `${name}: ${error ?? "failed"}`;
			});
			return row;
		},
	);
	const files = h("ul", { class: "files" });
	keyed(
		effect,
		files,
		(effect) => effect.get(mixer.show)?.recording?.files ?? [],
		(file) => file.path,
		(effect, file) => {
			const row = h("li", {});
			effect.run((effect) => {
				const { path, finished } = effect.get(file);
				const state =
					finished === null
						? "recording"
						: typeof finished === "object"
							? `failed: ${finished.failed}`
							: finished;
				row.textContent = `${basename(path)} — ${state}`;
				row.title = path;
			});
			return row;
		},
	);
	const recordings = h("section", {}, h("h3", {}, "Recording"), files);
	effect.run((effect) => {
		const show: Show | undefined = effect.get(mixer.show);
		recordings.hidden = !show?.recording?.files.length;
	});
	return h("div", {}, h("h2", {}, "Health"), summary, values, problems, recordings);
}
