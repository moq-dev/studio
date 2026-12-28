/**
 * The layers of the scene being edited, front to back, each with its sound
 * beside it, then every other source that can be heard.
 *
 * @module
 */

import { type Effect, type Getter, Signal } from "@moq/signals";
import { h, type Icon, icon, iconButton, keyed, setIcon } from "./dom.ts";
import { range } from "./fields.ts";
import { audible, audio, decibels, editing, gain, hearing, type Item, type Place, type Source } from "./state.ts";
import type { Studio } from "./studio.ts";

const KIND_ICONS: Record<Source["kind"], Icon> = {
	broadcast: "broadcast",
	color: "color",
	image: "image",
	media: "media",
	scene: "scene",
	text: "text",
};

/** An icon for what a source is, telling a guest's camera from their screen. */
export function sourceIcon(source: Source | undefined): Icon {
	if (source?.kind === "broadcast") {
		if (source.path.endsWith("/camera.hang")) return "camera";
		if (source.path.endsWith("/screen.hang")) return "screen";
	}
	return source ? KIND_ICONS[source.kind] : "alert";
}

/** The quietest gain a slider reaches, which it treats as silence. */
export const QUIET = -60;
export const LOUD = 12;

export function formatGain(db: number): string {
	if (db <= QUIET) return "−∞ dB";
	return `${db > 0 ? "+" : db < 0 ? "−" : ""}${Math.abs(db).toFixed(1)} dB`;
}

export function sliderGain(db: number): number {
	return db <= QUIET ? 0 : gain(db);
}

export function gainSlider(value: number): number {
	return Math.max(QUIET, decibels(value));
}

interface Entry {
	item: Item;
	place: Place;
	/** Where it is in its list, back to front. */
	index: number;
	source: Source | undefined;
}

export function layers(effect: Effect, studio: Studio, add: HTMLButtonElement): HTMLElement {
	const { mixer } = studio;
	const top = h("ol", { class: "layer-list" });
	const scene = h("ol", { class: "layer-list" });
	const others = h("ol", { class: "layer-list" });
	const title = h("h2");
	const empty = h("p", { class: "empty" });

	const entries = (effect: Effect, which: "top" | "scene"): Entry[] => {
		const show = effect.get(mixer.show);
		if (!show) return [];
		const edited = editing(show);
		const place: Place | undefined = which === "top" ? "top" : edited?.id;
		const items = which === "top" ? show.collection.top : edited?.items;
		if (place === undefined || !items) return [];
		// Listed as they stack: the front one first.
		return items
			.map((item, index) => ({ item, place, index, source: show.collection.sources[item.source] }))
			.reverse();
	};
	for (const [which, list] of [
		["top", top],
		["scene", scene],
	] as const) {
		keyed(
			effect,
			list,
			(effect) => entries(effect, which),
			(entry) => entry.item.id,
			(effect, entry) => layer(effect, studio, entry),
		);
	}
	const strays = (effect: Effect): string[] => {
		const show = effect.get(mixer.show);
		if (!show) return [];
		const shown = new Set([...show.collection.top, ...(editing(show)?.items ?? [])].map((item) => item.source));
		return Object.entries(show.collection.sources)
			.filter(([name, source]) => audible(source) && !shown.has(name))
			.map(([name]) => name);
	};
	keyed(
		effect,
		others,
		strays,
		(name) => name,
		(effect, name) => stray(effect, studio, name.peek()),
	);

	const topSection = h(
		"section",
		{ class: "layer-group top" },
		h("h3", {}, "Always on top", h("span", { class: "chip live" }, "Live on every scene")),
		top,
	);
	const otherSection = h("section", { class: "layer-group" }, h("h3", {}, "Other sound"), others);
	effect.run((effect) => {
		const show = effect.get(mixer.show);
		const edited = show && editing(show);
		title.textContent = edited?.name ?? "Layers";
		empty.textContent = edited
			? "Nothing in this scene yet. Add a guest, a file, or a title."
			: "No scene is on air. Take one, or edit one off air.";
		empty.hidden = Boolean(edited && edited.items.length > 0);
		topSection.hidden = !show || show.collection.top.length === 0;
	});
	effect.run((effect) => {
		otherSection.hidden = strays(effect).length === 0;
	});
	return h(
		"section",
		{ class: "panel layers", "aria-label": "Layers and audio" },
		h("header", {}, title, add),
		h("div", { class: "scroll" }, topSection, h("section", { class: "layer-group" }, scene, empty), otherSection),
	);
}

/** The row being dragged to a new place in its list. */
const dragging = new Signal<{ id: number; place: Place } | undefined>(undefined);

function layer(effect: Effect, studio: Studio, entry: Getter<Entry>): HTMLElement {
	const { mixer, selected } = studio;
	const { place, item } = entry.peek();
	const { id } = item;
	const patch = (what: string, patch: Parameters<typeof mixer.patchItem>[2]) =>
		studio.act(what, mixer.patchItem(place, id, patch));

	const eye = iconButton("eye", "Hide", () =>
		patch("show or hide the layer", { visible: !entry.peek().item.visible }),
	);
	const lock = iconButton("unlock", "Lock", () => patch("lock the layer", { locked: !entry.peek().item.locked }));
	const kind = h("span", { class: "layer-kind" });
	const label = h("span", { class: "layer-label" });
	const status = h("span", { class: "dot" });
	const name = h(
		"button",
		{ type: "button", class: "layer-name", onclick: () => selected.set(id) },
		kind,
		label,
		status,
	);
	const sound = h("div", { class: "layer-sound" });
	const root = h(
		"li",
		{ class: "layer", draggable: "true" },
		h("div", { class: "layer-row" }, eye, name, lock),
		sound,
	);

	effect.run((effect) => {
		const { item, source } = effect.get(entry);
		setIcon(eye, item.visible ? "eye" : "eyeOff", item.visible ? "Hide" : "Show");
		setIcon(lock, item.locked ? "lock" : "unlock", item.locked ? "Unlock" : "Lock");
		eye.setAttribute("aria-pressed", String(!item.visible));
		lock.setAttribute("aria-pressed", String(item.locked));
		root.classList.toggle("off", !item.visible);
		kind.replaceChildren(icon(sourceIcon(source)));
		label.textContent = item.source;
		name.title = item.source;
	});
	effect.run((effect) => root.setAttribute("aria-current", String(effect.get(selected) === id)));
	const source = effect.computed((effect) => effect.get(entry).item.source);
	effect.run((effect) => {
		const name = effect.get(source);
		if (name !== undefined) condition(effect, studio, name, status);
	});
	const heard = effect.computed((effect) => audible(effect.get(entry).source));
	effect.run((effect) => {
		const name = effect.get(source);
		sound.hidden = !effect.get(heard);
		if (name === undefined || sound.hidden) return;
		sound.append(...strip(effect, studio, name));
		effect.cleanup(() => sound.replaceChildren());
	});

	root.addEventListener("dragstart", (event) => {
		// A slider inside the row drags too.
		if ((event.target as Element).closest("input")) return event.preventDefault();
		dragging.set({ id, place });
		event.dataTransfer?.setData("text/plain", item.source);
	});
	root.addEventListener("dragend", () => {
		dragging.set(undefined);
	});
	root.addEventListener("dragover", (event) => {
		const drag = dragging.peek();
		if (!drag || drag.place !== place || drag.id === id) return;
		event.preventDefault();
		const { top, height } = root.getBoundingClientRect();
		root.dataset.drop = event.clientY < top + height / 2 ? "above" : "below";
	});
	root.addEventListener("dragleave", () => delete root.dataset.drop);
	root.addEventListener("drop", (event) => {
		const drag = dragging.peek();
		const side = root.dataset.drop;
		delete root.dataset.drop;
		if (!drag || !side) return;
		event.preventDefault();
		const show = mixer.show.peek();
		const items = place === "top" ? show?.collection.top : show && editing(show)?.items;
		const from = items?.findIndex((item) => item.id === drag.id) ?? -1;
		if (from < 0) return;
		// Above in the list is in front, one further along back to front.
		const gap = entry.peek().index + (side === "above" ? 1 : 0);
		const index = gap > from ? gap - 1 : gap;
		if (index !== from) studio.act("reorder the layers", mixer.patchItem(place, drag.id, { index }));
	});
	return root;
}

/** A source that can be heard but is not among the layers shown. */
function stray(effect: Effect, studio: Studio, name: string): HTMLElement {
	const status = h("span", { class: "dot" });
	condition(effect, studio, name, status);
	const source = studio.mixer.show.peek()?.collection.sources[name];
	return h(
		"li",
		{ class: "layer" },
		h(
			"div",
			{ class: "layer-row" },
			h(
				"span",
				{ class: "layer-name", title: name },
				h("span", { class: "layer-kind" }, icon(sourceIcon(source))),
				h("span", { class: "layer-label" }, name),
				status,
			),
			iconButton("add", "Add to this scene", () => studio.act(`add “${name}”`, studio.placeSource(name))),
		),
		h("div", { class: "layer-sound" }, ...strip(effect, studio, name)),
	);
}

const STATUS = {
	starting: "Starting",
	live: "Live",
	offline: "Offline",
	failed: "Failed",
	ended: "Ended",
	unknown: "Unknown",
} as const;

/** Show a source's condition as a colored dot, saying why it failed. */
export function condition(effect: Effect, studio: Studio, name: string, dot: HTMLElement): void {
	effect.run((effect) => {
		const known = effect.get(studio.mixer.conditions)[name];
		// A nested scene has no feed of its own to fail.
		dot.hidden = !known || known.kind === "scene" || known.kind === "color" || known.kind === "text";
		if (!known) return;
		dot.dataset.status = known.status;
		dot.title = known.error ? `${STATUS[known.status]}: ${known.error}` : STATUS[known.status];
	});
}

/** The Hear toggle, meter, and gain of one source. */
export function strip(effect: Effect, studio: Studio, name: string): HTMLElement[] {
	const { mixer } = studio;
	const hear = iconButton("sound", "Silence", () => {
		const show = mixer.show.peek();
		if (show) studio.act(`change the sound of “${name}”`, mixer.hear(name, !hearing(show, name)));
	});
	hear.classList.add("hear");
	effect.run((effect) => {
		const show = effect.get(mixer.show);
		const on = show ? hearing(show, name) : false;
		setIcon(hear, on ? "sound" : "soundOff", on ? `Silence ${name}` : `Hear ${name}`);
		hear.setAttribute("aria-pressed", String(on));
	});
	const slider = range(
		effect,
		{ label: `${name} gain`, min: QUIET, max: LOUD, step: 0.5, rest: 0 },
		(effect) => {
			const show = effect.get(mixer.show);
			return show ? gainSlider(audio(show, name).gain) : 0;
		},
		(db, gesture) =>
			studio.act(`change the gain of “${name}”`, mixer.patchAudio(name, { gain: sliderGain(db) }, gesture)),
	);
	const output = h("output", { class: "gain" });
	effect.run((effect) => {
		const show = effect.get(mixer.show);
		output.value = show ? formatGain(gainSlider(audio(show, name).gain)) : "";
	});
	return [hear, h("div", { class: "fader" }, meter(effect, studio, name), slider), output];
}

/** How much of the meter the quietest shown level leaves empty, in decibels under full scale. */
const FLOOR = 60;

export function meter(effect: Effect, studio: Studio, name: string): HTMLElement {
	const bar = h("div", { class: "meter-level" });
	const root = h("div", { class: "meter", "aria-hidden": "true" }, bar);
	effect.run((effect) => {
		const peak = effect.get(studio.mixer.levels)[name] ?? 0;
		const level = Math.min(1, Math.max(0, 1 + decibels(peak) / FLOOR));
		bar.style.clipPath = `inset(0 ${((1 - level) * 100).toFixed(1)}% 0 0)`;
		root.classList.toggle("clipping", peak >= 1);
	});
	return root;
}
