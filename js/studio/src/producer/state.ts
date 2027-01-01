/**
 * What the mixer reports, and the questions the page asks of it: pure data and
 * functions, so every rule here is tested without a browser or a mixer.
 *
 * @module
 */

/** A rectangle in canvas pixels. */
export interface Rect {
	x: number;
	y: number;
	width: number;
	height: number;
}

/** The fraction trimmed from each edge of a picture. */
export interface Crop {
	left: number;
	top: number;
	right: number;
	bottom: number;
}

/** An outline. The mixer leaves out what is at its default. */
export interface Shape {
	/** Top-left, top-right, bottom-right, bottom-left, from 0 to 0.5 of the shorter side. */
	corners?: [number, number, number, number];
	border?: number;
	color?: string;
}

/** A filter this page edits, or any other it passes through untouched. */
export type Filter =
	| { kind: "opacity"; amount: number }
	| { kind: "drop_shadow"; x: number; y: number; blur: number; color: string }
	| { kind: string; [field: string]: unknown };

/** One placement of a source. */
export interface Item {
	id: number;
	source: string;
	rect: Rect;
	visible: boolean;
	locked: boolean;
	shape: Shape;
	crop: Crop;
	filters: Filter[];
}

export interface Scene {
	id: number;
	name: string;
	/** Back to front. */
	items: Item[];
}

export interface TextSource {
	kind: "text";
	text: string;
	size?: number;
	color?: string;
	background?: string;
	padding?: number;
	radius?: number;
}

/** What a source is, as a scene file writes it. */
export type Source =
	| { kind: "image"; path: string }
	| { kind: "media"; path: string; loop?: boolean; restart?: boolean }
	| { kind: "color"; color: string }
	| { kind: "broadcast"; path: string }
	| TextSource
	| { kind: "scene"; scene: string };

export interface Audio {
	heard: boolean;
	gain: number;
	muted: boolean;
	pan?: number;
	/** Such as `80ms`. */
	delay?: string;
}

export interface Canvas {
	width: number;
	height: number;
	framerate: number;
}

export type Direction = "left" | "right" | "up" | "down";

export type Transition =
	| { kind: "fade"; duration: string }
	| { kind: "slide" | "wipe"; duration: string; direction: Direction };

export interface Collection {
	canvas: Canvas;
	transition: Transition;
	scenes: Scene[];
	/** Always on top, back to front. */
	top: Item[];
	sources: Record<string, Source>;
	audio: Record<string, Audio>;
}

export interface Guest {
	generation: number;
	invited: boolean;
	camera: boolean;
	screen: boolean;
	removed: boolean;
	renewal: string;
}

export interface Encode {
	codec: "h264" | "h265" | "av1";
	lines: number;
	framerate: number;
	bitrate: number;
	keyframe: string;
	constant: boolean;
}

export interface Destination {
	id: string;
	name: string;
	kind: "rtmp" | "whip";
	/** Absent for WHIP, whose address is a credential. */
	url?: string;
	enabled: boolean;
	audio: "opus" | "aac";
	encode: Encode;
	state: string;
	error: string | null;
}

export interface Recording {
	stopping: boolean;
	done: boolean;
	files: { path: string; finished: null | "saved" | "empty" | { failed: string } }[];
}

export interface Playback {
	play: number;
	begun_ms_ago: number | null;
	ended_ms_ago: number | null;
	stopped: boolean;
}

/** A source's condition, which changes without the show being edited. */
export interface SourceState {
	kind: Source["kind"];
	status: "starting" | "live" | "offline" | "failed" | "ended" | "unknown";
	error?: string;
	heard: boolean;
	muted: boolean;
	peak: number;
	playback?: Playback;
	width?: number;
	height?: number;
}

export interface Health {
	frame_time_us: number | null;
	gpu_copies: number;
	encoder_load: number;
	render_error: string | null;
}

export type Live = "off" | "starting" | "live" | "ending";

/** What only an edit or a command changes. */
export interface Show {
	revision: number;
	ops_revision: number;
	collection: Collection;
	program_scene: number | null;
	off_air_scene: number | null;
	undo: string | null;
	redo: string | null;
	guests: Record<string, Guest>;
	destinations: Destination[];
	recording: Recording | null;
}

/** What the mixer sends many times a second. */
interface Telemetry {
	revision: number;
	ops_revision?: number;
	sources: Record<string, SourceState>;
	peak_audio_levels: Record<string, number>;
	health: Health;
	live: Live;
}

/** The whole state, as a command answers and the socket sends after each change. */
export type State = Show & Telemetry;

/** A message on the WebSocket. */
export type Message =
	| ({ type: "state" } & State)
	| ({ type: "tick" } & Telemetry)
	| {
			type: "ops";
			ops_revision: number;
			guests: Record<string, Guest>;
			destinations: Destination[];
			recording: Recording | null;
	  };

/** A source's condition without what moves on every tick, so a view of it redraws only on a change. */
export interface Condition {
	kind: Source["kind"];
	status: SourceState["status"];
	error?: string;
	playback?: "playing" | "ended" | "stopped";
	size?: { width: number; height: number };
}

/** Everything the page shows, split by how often it changes. */
export interface Model {
	show?: Show;
	conditions: Record<string, Condition>;
	levels: Record<string, number>;
	health?: Health;
	live: Live;
}

export const EMPTY: Model = { conditions: {}, levels: {}, live: "off" };

function condition(source: SourceState): Condition {
	const { kind, status, error, playback, width, height } = source;
	const known: Condition = { kind, status };
	if (error) known.error = error;
	if (playback) known.playback = playback.stopped ? "stopped" : status === "ended" ? "ended" : "playing";
	if (width && height) known.size = { width, height };
	return known;
}

/** Whether two JSON values are equal, field by field. */
export function same(a: unknown, b: unknown): boolean {
	if (Object.is(a, b)) return true;
	if (!a || !b || typeof a !== "object" || typeof b !== "object") return false;
	if (Array.isArray(a) !== Array.isArray(b)) return false;
	const keys = Object.keys(a);
	return (
		keys.length === Object.keys(b).length &&
		keys.every(
			(key) =>
				Object.hasOwn(b, key) && same((a as Record<string, unknown>)[key], (b as Record<string, unknown>)[key]),
		)
	);
}

/**
 * `model` after the mixer reports `next`. Anything older than what is known is
 * dropped, since a command's answer and the socket race each other.
 */
export function reduce(model: Model, next: State | Telemetry | Extract<Message, { type: "ops" }>): Model {
	const currentShow = model.show;
	const incomingOps = "ops_revision" in next ? next.ops_revision : undefined;
	const currentOps = currentShow?.ops_revision ?? -1;
	const acceptDurable = "collection" in next && (!currentShow || next.revision >= currentShow.revision);
	const acceptOps = incomingOps !== undefined && incomingOps >= currentOps;
	if ("collection" in next && !acceptDurable && !acceptOps) return model;
	const acceptTelemetry = !currentShow || !("revision" in next) || next.revision >= currentShow.revision;
	const conditions =
		"sources" in next && acceptTelemetry
			? Object.fromEntries(Object.entries(next.sources).map(([name, source]) => [name, condition(source)]))
			: model.conditions;
	const levels = "peak_audio_levels" in next && acceptTelemetry ? next.peak_audio_levels : model.levels;
	const health = "health" in next && acceptTelemetry ? next.health : model.health;
	const live = "live" in next && acceptTelemetry ? next.live : model.live;
	let show = currentShow;
	if (acceptDurable && "collection" in next) {
		show = {
			revision: next.revision,
			ops_revision: Math.max(currentOps, incomingOps ?? currentOps),
			collection: next.collection,
			program_scene: next.program_scene,
			off_air_scene: next.off_air_scene,
			undo: next.undo,
			redo: next.redo,
			guests: currentShow?.guests ?? next.guests,
			destinations: currentShow?.destinations ?? next.destinations,
			recording: currentShow?.recording ?? next.recording,
		};
	}
	if (acceptOps && show && incomingOps !== undefined) {
		show = { ...show, ops_revision: incomingOps };
		if ("guests" in next) show.guests = next.guests;
		if ("destinations" in next) show.destinations = next.destinations;
		if ("recording" in next) show.recording = next.recording;
	}
	const updated: Model = {
		...model,
		conditions: same(model.conditions, conditions) ? model.conditions : conditions,
		levels: same(model.levels, levels) ? model.levels : levels,
		health: same(model.health, health) ? model.health : health,
		live,
		show: show && (same(model.show, show) ? model.show : show),
	};
	return same(updated, model) ? model : updated;
}

/** The scene the stage and layer list edit: the one off air, or the program. */
export function editing(show: Show): Scene | undefined {
	const id = show.off_air_scene ?? show.program_scene;
	return show.collection.scenes.find((scene) => scene.id === id);
}

/** Where an item is: its scene, or `"top"` for the layers over every scene. */
export type Place = number | "top";

/** Find the item `id` names among the layers being edited. */
export function find(show: Show, id: number | undefined): { item: Item; place: Place; index: number } | undefined {
	if (id === undefined) return;
	const scene = editing(show);
	const lists: [Place, Item[]][] = [["top", show.collection.top]];
	if (scene) lists.push([scene.id, scene.items]);
	for (const [place, items] of lists) {
		const index = items.findIndex((item) => item.id === id);
		if (index >= 0) return { item: items[index], place, index };
	}
	return;
}

/** Whether a source can be heard at all. */
export function audible(source: Source | undefined): boolean {
	return source?.kind === "media" || source?.kind === "broadcast";
}

/** How a source sounds until someone changes it. */
export const SILENT: Audio = { heard: false, gain: 1, muted: false };

/** The sound settings of `name`, which the mixer leaves out until they are set. */
export function audio(show: Show, name: string): Audio {
	return { ...SILENT, ...show.collection.audio[name] };
}

/** Whether `name` is in the program mix: what the Hear toggle shows. */
export function hearing(show: Show, name: string): boolean {
	const { heard, muted } = audio(show, name);
	return heard && !muted;
}

/** The names of every source the layers `items` draw, through nested scenes too. */
export function drawn(show: Show, items: readonly Item[]): Set<string> {
	const names = new Set<string>();
	const walk = (items: readonly Item[]) => {
		for (const item of items) {
			if (!item.visible || names.has(item.source)) continue;
			names.add(item.source);
			const source = show.collection.sources[item.source];
			if (source?.kind !== "scene") continue;
			walk(show.collection.scenes.find((scene) => scene.name === source.scene)?.items ?? []);
		}
	};
	walk(items);
	return names;
}

/** The names of the sources viewers see now. */
export function onProgram(show: Show): Set<string> {
	const scene = show.collection.scenes.find((scene) => scene.id === show.program_scene);
	return drawn(show, [...(scene?.items ?? []), ...show.collection.top]);
}

/** Whether any layer anywhere places `name`. */
export function placed(show: Show, name: string): boolean {
	const { scenes, top } = show.collection;
	return [top, ...scenes.map((scene) => scene.items)].some((items) => items.some((item) => item.source === name));
}

/** The sources a guest's camera and screen became, by the paths a room gives them. */
export function guestSources(show: Show, guest: string): { camera?: string; screen?: string } {
	const find = (kind: "camera" | "screen") =>
		Object.entries(show.collection.sources).find(
			([, source]) => source.kind === "broadcast" && `/${source.path}`.endsWith(`/${guest}/${kind}.hang`),
		)?.[0];
	return { camera: find("camera"), screen: find("screen") };
}

/** Whether `name` is publishing into the room, so joining under it would take their place. */
export function inRoom(show: Show | undefined, name: string): boolean {
	const guest = show?.guests[name];
	return guest !== undefined && !guest.removed && (guest.camera || guest.screen);
}

/** What a guest shares that can go on air, which is nothing once they are removed. */
export function sharing(show: Show, name: string): { camera?: string; screen?: string } {
	const guest = show.guests[name];
	if (!guest || guest.removed) return {};
	const { camera, screen } = guestSources(show, name);
	return { camera: guest.camera ? camera : undefined, screen: guest.screen ? screen : undefined };
}

/** Where a guest is on the way to air. */
export type Presence = "removed" | "invited" | "waiting" | "air";

export function presence(show: Show, name: string): Presence {
	const guest = show.guests[name];
	if (!guest || guest.removed) return "removed";
	if (!guest.camera && !guest.screen) return "invited";
	const { camera, screen } = guestSources(show, name);
	const seen = onProgram(show);
	const on = [camera, screen].some((source) => source && (seen.has(source) || hearing(show, source)));
	return on ? "air" : "waiting";
}

/** `base`, or the first of `base 2`, `base 3` and so on that is not `taken`. */
export function unique(base: string, taken: Iterable<string>): string {
	const names = new Set(taken);
	if (!names.has(base)) return base;
	let number = 2;
	while (names.has(`${base} ${number}`)) number++;
	return `${base} ${number}`;
}

/** The last piece of a path without its extension, to name a source after. */
export function basename(path: string): string {
	const last = path.split(/[\\/]/).filter(Boolean).at(-1) ?? path;
	return last.replace(/\.[^.]+$/, "") || last;
}

/** The one filter of `kind`, if there is one. */
export function filter<K extends "opacity" | "drop_shadow">(
	item: Item,
	kind: K,
): Extract<Filter, { kind: K }> | undefined {
	return item.filters.find((filter) => filter.kind === kind) as Extract<Filter, { kind: K }> | undefined;
}

/** `filters` with the one of `kind` replaced where it is, added at the end, or removed. */
export function withFilter(filters: readonly Filter[], kind: string, next: Filter | undefined): Filter[] {
	const at = filters.findIndex((filter) => filter.kind === kind);
	if (at < 0) return next ? [...filters, next] : [...filters];
	return filters.flatMap((filter, index) => (index === at ? (next ? [next] : []) : [filter]));
}

const UNITS: Record<string, number> = { ns: 1e-6, us: 1e-3, ms: 1, s: 1000, m: 60_000 };

/** Milliseconds in a duration the mixer writes, such as `1s 500ms`. */
export function milliseconds(duration: string | undefined): number {
	let total = 0;
	for (const [, amount, unit] of (duration ?? "").matchAll(/(\d+)\s*(ns|us|ms|s|m)(?![a-z])/g)) {
		total += Number(amount) * UNITS[unit];
	}
	return total;
}

/** A linear gain in decibels, for people. */
export function decibels(gain: number): number {
	return gain > 0 ? 20 * Math.log10(gain) : Number.NEGATIVE_INFINITY;
}

/** The linear gain of `db`. */
export function gain(db: number): number {
	return 10 ** (db / 20);
}

/** Whether the mixer is writing a recording. */
export function recording(show: Show): boolean {
	return show.recording !== null && !show.recording.done;
}

/** How the mixer is coping, and the first thing wrong with it. */
export function diagnose(
	health: Health | undefined,
	canvas: Canvas | undefined,
): { level: "good" | "warn" | "bad"; reason: string } {
	if (!health || !canvas) return { level: "warn", reason: "Waiting for the mixer" };
	if (health.render_error) return { level: "bad", reason: health.render_error };
	const budget = 1000 / canvas.framerate;
	const spent = (health.frame_time_us ?? 0) / 1000;
	if (spent > budget) {
		return { level: "bad", reason: `Frames take ${spent.toFixed(1)} ms, over the ${budget.toFixed(1)} ms budget` };
	}
	return { level: "good", reason: "Rendering on time" };
}
