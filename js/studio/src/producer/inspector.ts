/**
 * Everything about the selected layer: its place, shape, effects, sound, and
 * the source it shows.
 *
 * @module
 */

import type { Effect, Getter } from "@moq/signals";
import type { ItemPatch } from "../api.ts";
import { h, icon, iconButton, keyed } from "./dom.ts";
import { color, number, select, slider, text, toggle } from "./fields.ts";
import { fit, recrop, round, UNCROPPED } from "./geometry.ts";
import { formatGain, gainSlider, LOUD, QUIET, sliderGain, strip } from "./layers.ts";
import {
	audible,
	audio,
	type Filter,
	filter,
	find,
	type Item,
	milliseconds,
	type Place,
	type Rect,
	type Source,
	type TextSource,
	withFilter,
} from "./state.ts";
import type { Studio } from "./studio.ts";

interface Selection {
	item: Item;
	place: Place;
	index: number;
	/** How many layers share its list. */
	count: number;
	source: Source | undefined;
}

const percent = (value: number) => `${Math.round(value * 100)}%`;
const pixels = (value: number) => `${Math.round(value)} px`;

function group(title: string, ...children: (Node | undefined)[]): HTMLElement {
	return h("section", { class: "group" }, h("h3", {}, title), ...children);
}

export function inspector(effect: Effect, studio: Studio): HTMLElement {
	const { mixer, selected } = studio;
	const body = h("div", {});
	const selection = (effect: Effect): Selection[] => {
		const show = effect.get(mixer.show);
		const found = show && find(show, effect.get(selected));
		if (!found) return [];
		const { collection } = show;
		const items =
			found.place === "top" ? collection.top : collection.scenes.find(({ id }) => id === found.place)?.items;
		return [{ ...found, count: items?.length ?? 0, source: collection.sources[found.item.source] }];
	};
	keyed(
		effect,
		body,
		selection,
		({ item, source }) => `${item.id} ${source?.kind} ${item.source}`,
		(effect, selection) => details(effect, studio, selection),
	);
	const empty = h("p", { class: "empty" }, "Select a layer on the stage or in the list to change it.");
	effect.run((effect) => {
		empty.hidden = selection(effect).length > 0;
	});
	return h("div", { class: "inspector" }, empty, body);
}

function details(effect: Effect, studio: Studio, selection: Getter<Selection>): HTMLElement {
	const { mixer } = studio;
	const { item, place, source } = selection.peek();
	const name = item.source;
	const patch = (what: string, change: ItemPatch, gesture?: number) =>
		studio.act(what, mixer.patchItem(item.id, change, gesture));
	const now = () => selection.peek().item;

	const front = iconButton("up", "Bring forward", () =>
		patch("reorder the layers", { index: selection.peek().index + 1 }),
	);
	const behind = iconButton("down", "Send backward", () =>
		patch("reorder the layers", { index: selection.peek().index - 1 }),
	);
	effect.run((effect) => {
		const { index, count } = effect.get(selection);
		front.disabled = index >= count - 1;
		behind.disabled = index <= 0;
	});
	return h(
		"div",
		{},
		h(
			"header",
			{ class: "selection" },
			h("strong", { title: name }, name),
			front,
			behind,
			iconButton("copy", "Duplicate", () => studio.duplicateSelected()),
			iconButton("trash", "Remove from the scene", () => studio.removeSelected(), { class: "danger" }),
		),
		place === "top"
			? h("p", { class: "warning" }, "This layer is over every scene. Changes are live at once.")
			: undefined,
		source ? settings(effect, studio, name, source.kind) : undefined,
		swap(effect, studio, name),
		transform(effect, studio, selection, patch),
		appearance(effect, selection, now, patch),
		crop(effect, studio, selection, now, patch),
		audible(source) ? sound(effect, studio, name) : undefined,
	);
}

type Patch = (what: string, change: ItemPatch, gesture?: number) => void;

function swap(effect: Effect, studio: Studio, name: string): HTMLElement {
	return group(
		"Source",
		select(
			effect,
			"Show",
			(effect) =>
				Object.keys(effect.get(studio.mixer.show)?.collection.sources ?? {}).map((name) => [name, name]),
			() => name,
			(next) => studio.swap(next),
		),
	);
}

function transform(effect: Effect, studio: Studio, selection: Getter<Selection>, patch: Patch): HTMLElement {
	const side = (label: string, field: keyof Rect, min?: number) =>
		number(
			effect,
			{ label, min },
			(effect) => effect.get(selection).item.rect[field],
			(value) => patch("move the layer", { rect: { ...selection.peek().item.rect, [field]: value } }),
		);
	const arrange = (label: string, change: (rect: Rect, canvas: Rect) => Rect | undefined) =>
		h(
			"button",
			{
				type: "button",
				onclick: () => {
					const canvas = studio.mixer.show.peek()?.collection.canvas;
					if (!canvas) return;
					const rect = change(selection.peek().item.rect, {
						x: 0,
						y: 0,
						width: canvas.width,
						height: canvas.height,
					});
					if (rect) patch("move the layer", { rect: round(rect) });
				},
			},
			label,
		);
	return group(
		"Position",
		h("div", { class: "grid" }, side("X", "x"), side("Y", "y"), side("W", "width", 1), side("H", "height", 1)),
		h(
			"div",
			{ class: "buttons" },
			arrange("Fit", (rect, canvas) => fit(canvas, rect)),
			arrange("Fill", (_, canvas) => canvas),
			arrange("Center", (rect, canvas) => ({
				...rect,
				x: (canvas.width - rect.width) / 2,
				y: (canvas.height - rect.height) / 2,
			})),
		),
	);
}

const SHADOW = { kind: "drop_shadow", x: 0, y: 8, blur: 16, color: "#00000099" } as const;

function appearance(effect: Effect, selection: Getter<Selection>, now: () => Item, patch: Patch): HTMLElement {
	const filters = (what: string, kind: string, next: Filter | undefined, gesture?: number) =>
		patch(what, { filters: withFilter(now().filters, kind, next) }, gesture);
	const shadow = (effect: Effect) => filter(effect.get(selection).item, "drop_shadow");
	const shade = (
		change: Partial<typeof SHADOW | { x: number; y: number; blur: number; color: string }>,
		gesture?: number,
	) =>
		filters("change the shadow", "drop_shadow", { ...SHADOW, ...filter(now(), "drop_shadow"), ...change }, gesture);
	const more = h(
		"div",
		{ class: "nested" },
		slider(
			effect,
			{ label: "Across", min: -60, max: 60, step: 1, rest: 0, format: pixels },
			(effect) => shadow(effect)?.x ?? SHADOW.x,
			(x, gesture) => shade({ x }, gesture),
		),
		slider(
			effect,
			{ label: "Down", min: -60, max: 60, step: 1, rest: 0, format: pixels },
			(effect) => shadow(effect)?.y ?? SHADOW.y,
			(y, gesture) => shade({ y }, gesture),
		),
		slider(
			effect,
			{ label: "Blur", min: 0, max: 80, step: 1, format: pixels },
			(effect) => shadow(effect)?.blur ?? SHADOW.blur,
			(blur, gesture) => shade({ blur }, gesture),
		),
		color(
			effect,
			"Color",
			(effect) => shadow(effect)?.color ?? SHADOW.color,
			(color) => shade({ color }),
		),
	);
	effect.run((effect) => {
		more.hidden = !shadow(effect);
	});
	return group(
		"Appearance",
		slider(
			effect,
			{ label: "Opacity", min: 0, max: 1, step: 0.01, rest: 1, format: percent },
			(effect) => filter(effect.get(selection).item, "opacity")?.amount ?? 1,
			(amount, gesture) =>
				filters("change the opacity", "opacity", amount < 1 ? { kind: "opacity", amount } : undefined, gesture),
		),
		slider(
			effect,
			{ label: "Corners", min: 0, max: 0.5, step: 0.01, rest: 0, format: (value) => percent(value * 2) },
			(effect) => Math.max(...(effect.get(selection).item.shape.corners ?? [0])),
			(corner, gesture) =>
				patch(
					"round the corners",
					{ shape: { ...now().shape, corners: [corner, corner, corner, corner] } },
					gesture,
				),
		),
		slider(
			effect,
			{ label: "Border", min: 0, max: 40, step: 1, rest: 0, format: pixels },
			(effect) => effect.get(selection).item.shape.border ?? 0,
			(border, gesture) => patch("change the border", { shape: { ...now().shape, border } }, gesture),
		),
		color(
			effect,
			"Border color",
			(effect) => effect.get(selection).item.shape.color ?? "#ffffff",
			(color) => patch("change the border", { shape: { ...now().shape, color } }),
		),
		toggle(
			effect,
			"Shadow",
			(effect) => shadow(effect) !== undefined,
			(on) => filters("change the shadow", "drop_shadow", on ? { ...SHADOW } : undefined),
		),
		more,
	);
}

function crop(
	effect: Effect,
	studio: Studio,
	selection: Getter<Selection>,
	now: () => Item,
	patch: Patch,
): HTMLElement {
	const set = (next: Item["crop"]) => {
		const { rect, crop } = now();
		patch("crop the layer", { rect: round(recrop(rect, crop, next)), crop: next });
	};
	const edge = (label: string, side: keyof Item["crop"], opposite: keyof Item["crop"]) =>
		number(
			effect,
			{ label, min: 0, max: 99, unit: "%" },
			(effect) => effect.get(selection).item.crop[side] * 100,
			(value) => {
				const { crop } = now();
				// Something of the picture has to stay in view.
				const most = 0.99 - crop[opposite];
				set({ ...crop, [side]: Math.min(value / 100, most) });
			},
		);
	const handles = h("button", { type: "button" }, icon("crop"), "Crop on the stage");
	handles.addEventListener("click", () => studio.cropping.update((on) => !on));
	effect.run((effect) => handles.setAttribute("aria-pressed", String(effect.get(studio.cropping))));
	return group(
		"Crop",
		h(
			"div",
			{ class: "grid" },
			edge("L", "left", "right"),
			edge("R", "right", "left"),
			edge("T", "top", "bottom"),
			edge("B", "bottom", "top"),
		),
		h(
			"div",
			{ class: "buttons" },
			handles,
			h(
				"button",
				{
					type: "button",
					onclick: () => set(UNCROPPED),
				},
				"Reset",
			),
		),
	);
}

function sound(effect: Effect, studio: Studio, name: string): HTMLElement {
	const { mixer } = studio;
	const read = (effect: Effect) => {
		const show = effect.get(mixer.show);
		return show ? audio(show, name) : undefined;
	};
	return group(
		"Sound",
		h(
			"div",
			{ class: "layer-sound" },
			...strip(effect, studio, name).slice(0, 1),
			h("span", { class: "hint" }, "In the mix"),
		),
		slider(
			effect,
			{ label: "Gain", min: QUIET, max: LOUD, step: 0.5, rest: 0, format: formatGain },
			(effect) => gainSlider(read(effect)?.gain ?? 1),
			(db, gesture) => studio.act("change the gain", mixer.patchAudio(name, { gain: sliderGain(db) }, gesture)),
		),
		slider(
			effect,
			{
				label: "Pan",
				min: -1,
				max: 1,
				step: 0.05,
				rest: 0,
				format: (pan) => (pan === 0 ? "Center" : `${percent(Math.abs(pan))} ${pan < 0 ? "left" : "right"}`),
			},
			(effect) => read(effect)?.pan ?? 0,
			(pan, gesture) => studio.act("pan the sound", mixer.patchAudio(name, { pan }, gesture)),
		),
		slider(
			effect,
			{ label: "Delay", min: 0, max: 2000, step: 10, rest: 0, format: (ms) => `${ms} ms` },
			(effect) => milliseconds(read(effect)?.delay),
			(delay, gesture) => studio.act("delay the sound", mixer.patchAudio(name, { delay }, gesture)),
		),
	);
}

/** What the source itself is, wherever it is placed. */
function settings(effect: Effect, studio: Studio, name: string, kind: Source["kind"]): HTMLElement | undefined {
	const { mixer } = studio;
	const get = <K extends Source["kind"]>(source: Source | undefined, kind: K) =>
		source?.kind === kind ? (source as Extract<Source, { kind: K }>) : undefined;
	const read = <K extends Source["kind"]>(effect: Effect, kind: K) =>
		get(effect.get(mixer.show)?.collection.sources[name], kind);
	const write = <K extends Source["kind"]>(kind: K, change: Partial<Extract<Source, { kind: K }>>) => {
		const current = get(mixer.show.peek()?.collection.sources[name], kind);
		if (current) studio.act(`change “${name}”`, mixer.putSource(name, { ...current, ...change } as Source));
	};
	switch (kind) {
		case "text": {
			const words = (change: Partial<TextSource>) => write("text", change);
			const whole = (label: string, field: "size" | "padding" | "radius", rest: number, max: number) =>
				number(
					effect,
					{ label, min: field === "size" ? 1 : 0, max, unit: "px" },
					(effect) => read(effect, "text")?.[field] ?? rest,
					(value) => words({ [field]: Math.round(value) }),
				);
			const backdrop = color(
				effect,
				"Box color",
				(effect) => read(effect, "text")?.background ?? "#000000b3",
				(background) => words({ background }),
			);
			effect.run((effect) => {
				backdrop.hidden = read(effect, "text")?.background === undefined;
			});
			return group(
				"Text",
				text(
					effect,
					{ label: "Text", rows: 3 },
					(effect) => read(effect, "text")?.text ?? "",
					(text) => words({ text }),
				),
				h("p", { class: "hint" }, "Leave the box or press Ctrl+Enter or Command+Enter to apply."),
				whole("Size", "size", 48, 1000),
				color(
					effect,
					"Color",
					(effect) => read(effect, "text")?.color ?? "#ffffff",
					(color) => words({ color }),
				),
				toggle(
					effect,
					"Box",
					(effect) => read(effect, "text")?.background !== undefined,
					(on) => words({ background: on ? "#000000b3" : undefined }),
				),
				backdrop,
				whole("Padding", "padding", 0, 500),
				whole("Radius", "radius", 0, 500),
			);
		}
		case "color":
			return group(
				"Color",
				color(
					effect,
					"Color",
					(effect) => read(effect, "color")?.color ?? "#000000",
					(color) => write("color", { color }),
				),
			);
		case "media": {
			const play = h("button", { type: "button", class: "play" }, icon("play"), "Play");
			play.addEventListener("click", () => studio.act(`play “${name}”`, mixer.play(name)));
			const stop = h("button", { type: "button" }, icon("stop"), "Stop");
			stop.addEventListener("click", () => studio.act(`stop “${name}”`, mixer.stop(name)));
			effect.run((effect) => {
				const playing = effect.get(mixer.conditions)[name]?.playback === "playing";
				play.lastChild?.replaceWith(playing ? "Restart" : "Play");
				stop.disabled = !playing;
			});
			return group(
				"Media",
				h("div", { class: "buttons" }, play, stop),
				toggle(
					effect,
					"Loop",
					(effect) => read(effect, "media")?.loop ?? false,
					(loop) => write("media", { loop }),
				),
				toggle(
					effect,
					"Restart on air",
					(effect) => read(effect, "media")?.restart ?? false,
					(restart) => write("media", { restart }),
				),
				text(
					effect,
					{ label: "File" },
					(effect) => read(effect, "media")?.path ?? "",
					(path) => write("media", { path }),
				),
			);
		}
		case "image":
			return group(
				"Image",
				text(
					effect,
					{ label: "File" },
					(effect) => read(effect, "image")?.path ?? "",
					(path) => write("image", { path }),
				),
			);
		case "broadcast":
			return group(
				"Broadcast",
				text(
					effect,
					{ label: "Path" },
					(effect) => read(effect, "broadcast")?.path ?? "",
					(path) => write("broadcast", { path }),
				),
			);
		case "scene":
			return group(
				"Scene",
				select(
					effect,
					"Scene",
					(effect) => (effect.get(mixer.show)?.collection.scenes ?? []).map(({ name }) => [name, name]),
					(effect) => read(effect, "scene")?.scene ?? "",
					(scene) => write("scene", { scene }),
				),
			);
	}
}
