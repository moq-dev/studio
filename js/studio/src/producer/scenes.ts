/**
 * The scene strip: a live card per scene that goes on air with one click, and
 * the transition it goes by.
 *
 * @module
 */

import type { Effect, Getter } from "@moq/signals";
import { h, icon, iconButton, keyed, popover } from "./dom.ts";
import { follow, number, select } from "./fields.ts";
import { thumbnail } from "./preview.ts";
import { type Direction, milliseconds, type Scene, type Transition, unique } from "./state.ts";
import type { Studio } from "./studio.ts";

/** A scene card moves about once a second: enough to recognize, cheap for a long strip. */
const CARD_PERIOD = 1000;

export function scenes(effect: Effect, studio: Studio): HTMLElement {
	const { mixer } = studio;
	const list = h("div", { class: "cards", role: "list" });
	keyed(
		effect,
		list,
		(effect) => effect.get(mixer.show)?.collection.scenes ?? [],
		(scene) => scene.id,
		(effect, scene) => card(effect, studio, scene),
	);
	const add = h("button", { type: "button", class: "card-add", title: "Add a scene" }, icon("add"), "Scene");
	add.addEventListener("click", () => {
		const names = mixer.show.peek()?.collection.scenes.map((scene) => scene.name) ?? [];
		const name = unique("Scene", names);
		const adding = mixer.addScene(name).then((state) => {
			// A new scene is empty, so it opens off air to be built.
			const made = state.collection.scenes.find((scene) => scene.name === name);
			if (made && state.program_scene !== null) return mixer.offAir(made.id);
			return state;
		});
		studio.act("add a scene", adding);
	});
	return h(
		"section",
		{ class: "scenes", "aria-label": "Scenes" },
		h("div", { class: "strip" }, list, add),
		transition(effect, studio),
	);
}

function card(effect: Effect, studio: Studio, scene: Getter<Scene>): HTMLElement {
	const { mixer } = studio;
	const { id } = scene.peek();
	const picture = h("canvas", { class: "thumb" });
	thumbnail(effect, mixer, picture, { scene: id }, CARD_PERIOD);

	const badge = h("span", { class: "badge" });
	const key = h("kbd");
	const take = h(
		"button",
		{ type: "button", class: "card-take", onclick: () => studio.act("take the scene", mixer.take(id)) },
		picture,
		key,
		badge,
	);
	const name = h("input", { class: "card-name", "aria-label": "Scene name", spellcheck: "false" });
	const entered = follow(
		effect,
		name,
		(effect) => effect.get(scene).name,
		(value) => {
			if (name.value !== value) name.value = value;
		},
	);
	effect.run((effect) => {
		const value = effect.get(scene).name;
		take.setAttribute("aria-label", `Take ${value}`);
		take.title = `Take ${value}`;
	});
	name.addEventListener("change", () => {
		const next = name.value.trim();
		const renamed = next && next !== scene.peek().name;
		entered(
			renamed ? studio.attempt(`rename the scene to “${next}”`, mixer.patchScene(id, { name: next })) : undefined,
		);
	});
	name.addEventListener("keydown", (event) => {
		if (event.key === "Enter") name.blur();
	});

	const cut = iconButton("cut", "Cut to this scene", () => studio.act("cut to the scene", mixer.cut(id)));
	const edit = iconButton("edit", "Edit off air", () => studio.act("open the scene", mixer.offAir(id)));
	const more = iconButton("more", "More", () => {});
	const menu = h("div", { class: "menu" });
	const entry = (name: string, run: () => void, danger = false) => {
		const button = h("button", { type: "button", class: danger ? "danger" : "" }, name);
		button.addEventListener("click", () => {
			menu.hidePopover();
			run();
		});
		menu.append(button);
		return button;
	};
	const move = (by: number) => {
		const at = mixer.show.peek()?.collection.scenes.findIndex((other) => other.id === id) ?? -1;
		if (at >= 0 && at + by >= 0) studio.act("move the scene", mixer.patchScene(id, { index: at + by }));
	};
	entry("Rename", () => name.select());
	entry("Duplicate", () => studio.act("duplicate the scene", studio.duplicateScene(id)));
	const left = entry("Move left", () => move(-1));
	const right = entry("Move right", () => move(1));
	const remove = entry("Delete", () => studio.act("delete the scene", mixer.removeScene(id)), true);
	popover(more, menu);

	const root = h(
		"div",
		{ class: "card", role: "listitem" },
		take,
		h("div", { class: "card-row" }, name, cut, edit, more, menu),
	);
	effect.run((effect) => {
		const show = effect.get(mixer.show);
		if (!show) return;
		const on = show.program_scene === id;
		const staged = show.off_air_scene === id;
		root.dataset.tally = on ? "program" : staged ? "off-air" : "";
		badge.textContent = on ? "On air" : staged ? "Off air" : "";
		badge.hidden = !on && !staged;
		const at = show.collection.scenes.findIndex((other) => other.id === id);
		key.textContent = at < 9 ? String(at + 1) : "";
		key.hidden = at >= 9;
		left.disabled = at === 0;
		right.disabled = at === show.collection.scenes.length - 1;
		// Deleting what viewers watch would drop them to blank.
		remove.disabled = on;
		remove.title = on ? "Take another scene first" : "";
	});
	return root;
}

const KINDS = [
	["fade", "Fade"],
	["slide", "Slide"],
	["wipe", "Wipe"],
] as const;
const DIRECTIONS = [
	["left", "Left"],
	["right", "Right"],
	["up", "Up"],
	["down", "Down"],
] as const;

function transition(effect: Effect, studio: Studio): HTMLElement {
	const { mixer } = studio;
	const current = (): Transition => mixer.show.peek()?.collection.transition ?? { kind: "fade", duration: "300ms" };
	const read = (effect: Effect): Transition => effect.get(mixer.show)?.collection.transition ?? current();
	const write = (kind: Transition["kind"], ms: number, direction: Direction) => {
		const duration = `${Math.round(ms)}ms`;
		const transition: Transition = kind === "fade" ? { kind, duration } : { kind, duration, direction };
		return studio.attempt("change the transition", mixer.patchShow({ transition }));
	};
	const heading = (transition: Transition) => (transition.kind === "fade" ? "left" : transition.direction);
	const direction = select<Direction>(
		effect,
		"Toward",
		() => DIRECTIONS,
		(effect) => heading(read(effect)),
		(direction) => write(current().kind, milliseconds(current().duration), direction),
	);
	effect.run((effect) => {
		direction.hidden = read(effect).kind === "fade";
	});
	return h(
		"div",
		{ class: "transition", role: "group", "aria-label": "Transition" },
		select<Transition["kind"]>(
			effect,
			"Transition",
			() => KINDS,
			(effect) => read(effect).kind,
			(kind) => write(kind, milliseconds(current().duration), heading(current())),
		),
		number(
			effect,
			{ label: "Duration", min: 0, max: 10_000, step: 50, unit: "ms" },
			(effect) => milliseconds(read(effect).duration),
			(ms) => write(current().kind, ms, heading(current())),
		),
		direction,
	);
}
