/**
 * Keyboard shortcuts.
 *
 * @module
 */

import type { Effect } from "@moq/signals";
import { gesture } from "../api.ts";
import { find } from "./state.ts";
import type { Studio } from "./studio.ts";

const ARROWS: Record<string, readonly [number, number]> = {
	ArrowLeft: [-1, 0],
	ArrowRight: [1, 0],
	ArrowUp: [0, -1],
	ArrowDown: [0, 1],
};

/** Whether `target` takes keys itself. */
function typing(target: EventTarget | null): boolean {
	return target instanceof Element && target.closest("input, textarea, select, [popover]:popover-open") !== null;
}

/** Whether `target` undoes what is typed in it. A slider or a menu cannot. */
function typesText(target: EventTarget | null): boolean {
	return (
		target instanceof Element && target.matches("textarea, input:not([type=range], [type=checkbox], [type=color])")
	);
}

export function shortcuts(effect: Effect, studio: Studio): void {
	const { mixer, selected } = studio;
	// Holding an arrow, or tapping it, is one move until the key rests.
	let nudge: number | undefined;
	let rest: ReturnType<typeof setTimeout> | undefined;
	effect.cleanup(() => clearTimeout(rest));
	effect.run((effect) => {
		effect.get(selected);
		nudge = undefined;
	});

	effect.event(document, "keydown", (event) => {
		// Keys that spell a character, through an input method or AltGr, which reads as Ctrl+Alt.
		if (event.isComposing || event.altKey) return;
		const history = (event.ctrlKey || event.metaKey) && /^[zy]$/i.test(event.key);
		if (history ? typesText(event.target) : typing(event.target)) return;
		// Escape closes an open menu before it means anything else.
		if (event.key === "Escape" && document.querySelector(":popover-open")) return;
		const { key } = event;
		if (event.ctrlKey || event.metaKey) {
			const letter = key.toLowerCase();
			// What was undone is over, so the next nudge starts a move of its own.
			if (letter === "z" || letter === "y") nudge = undefined;
			if (letter === "z")
				studio.act(event.shiftKey ? "redo" : "undo", event.shiftKey ? mixer.redo() : mixer.undo());
			else if (letter === "y") studio.act("redo", mixer.redo());
			else if (letter === "d" && selected.peek() !== undefined) studio.duplicateSelected();
			else return;
			event.preventDefault();
			return;
		}

		if (/^[1-9]$/.test(key) && !event.repeat) {
			const scene = mixer.show.peek()?.collection.scenes[Number(key) - 1];
			if (scene) studio.act("take the scene", mixer.take(scene.id));
			return;
		}
		const show = mixer.show.peek();
		const found = show && find(show, selected.peek());
		if (selected.peek() === undefined) return;
		if (key === "Escape") {
			selected.set(undefined);
			studio.cropping.set(false);
		} else if (key === "Delete" || key === "Backspace") {
			event.preventDefault();
			if (!found?.item.locked) studio.removeSelected();
		} else if (key in ARROWS) {
			if (!found || found.item.locked) return;
			event.preventDefault();
			nudge ??= gesture();
			clearTimeout(rest);
			rest = setTimeout(() => {
				nudge = undefined;
			}, 600);
			const [x, y] = ARROWS[key];
			const step = event.shiftKey ? 10 : 1;
			const { rect } = found.item;
			studio.patchSelected(
				"move the layer",
				{ rect: { ...rect, x: rect.x + x * step, y: rect.y + y * step } },
				nudge,
			);
		}
	});
}
