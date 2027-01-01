/**
 * Dragging with a pointer, and reordering a list by dragging its rows: when
 * each starts and ends, apart from what it changes.
 *
 * @module
 */

import type { Effect } from "@moq/signals";

/** Whether a press means to select or drag, rather than open a menu or pinch. */
export function primary(event: PointerEvent): boolean {
	return event.isPrimary && event.button === 0;
}

/** Follow `pointerId`, which `surface` captured, calling `move` until it comes up or is lost, then `done` once. */
export function track(
	surface: EventTarget,
	pointerId: number,
	move: (event: PointerEvent) => void,
	done: () => void,
): void {
	const listening = new AbortController();
	const on = (type: string, run: (event: PointerEvent) => void) =>
		surface.addEventListener(
			type,
			(event) => {
				if ((event as PointerEvent).pointerId === pointerId) run(event as PointerEvent);
			},
			{ signal: listening.signal },
		);
	const end = () => {
		if (listening.signal.aborted) return;
		listening.abort();
		done();
	};
	// No button down: it came up where no one could tell this page.
	on("pointermove", (event) => (event.buttons === 0 ? end() : move(event)));
	on("pointerup", end);
	on("pointercancel", end);
	on("lostpointercapture", (event) => {
		// A touch hands its capture from what it hit to the surface, which ends nothing.
		if (event.target === surface) end();
	});
}

/** The row of one list being dragged to a new place in it. */
export interface Drag {
	id?: number;
}

export interface Row {
	id: number;
	/** What another app gets from a drop there. */
	label: () => string;
	/** The row `id` was let go above or below this one. */
	drop: (id: number, side: "above" | "below") => void;
}

/** Let `root` be dragged among the rows that share `drag`, and take their drops. */
export function reorderable(
	effect: Effect,
	root: Pick<HTMLElement, "addEventListener" | "contains" | "dataset" | "getBoundingClientRect">,
	drag: Drag,
	{ id, label, drop }: Row,
): void {
	// A drag starts on the row whatever was pressed, and a slider inside it drags too.
	let onInput = false;
	root.addEventListener("pointerdown", (event) => {
		onInput = (event.target as Element).closest("input") !== null;
	});
	root.addEventListener("dragstart", (event) => {
		if (onInput) return event.preventDefault();
		drag.id = id;
		event.dataTransfer?.setData("text/plain", label());
	});
	const over = () => {
		if (drag.id === id) drag.id = undefined;
	};
	root.addEventListener("dragend", over);
	// A row removed mid-drag never hears that it ended.
	effect.cleanup(over);
	root.addEventListener("dragover", (event) => {
		if (drag.id === undefined || drag.id === id) return;
		event.preventDefault();
		const { top, height } = root.getBoundingClientRect();
		root.dataset.drop = event.clientY < top + height / 2 ? "above" : "below";
	});
	root.addEventListener("dragleave", (event) => {
		// Crossing onto a child is not leaving.
		if (!root.contains(event.relatedTarget as Node | null)) delete root.dataset.drop;
	});
	root.addEventListener("drop", (event) => {
		const side = root.dataset.drop;
		delete root.dataset.drop;
		if (drag.id === undefined || (side !== "above" && side !== "below")) return;
		event.preventDefault();
		drop(drag.id, side);
	});
}
