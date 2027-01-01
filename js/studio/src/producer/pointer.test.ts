import { expect, onTestFinished, test } from "bun:test";
import { Effect } from "@moq/signals";
import { type Drag, primary, reorderable, track } from "./pointer.ts";

const event = (type: string, fields: object = {}) =>
	Object.assign(new Event(type, { cancelable: true, bubbles: true }), fields);

function dragging() {
	const surface = new EventTarget();
	const seen = { moves: 0, ended: 0 };
	track(
		surface,
		1,
		() => seen.moves++,
		() => seen.ended++,
	);
	const send = (type: string, fields: object = {}) =>
		surface.dispatchEvent(event(type, { pointerId: 1, buttons: 1, ...fields }));
	return { surface, seen, send };
}

test("a drag ends once, however the pointer goes, and moves nothing after", () => {
	for (const [type, fields] of [
		["pointerup", {}],
		["pointercancel", {}],
		["lostpointercapture", {}],
		["pointermove", { buttons: 0 }],
	] as const) {
		const { seen, send } = dragging();
		send("pointermove");
		send(type, fields);
		send("pointermove");
		send("lostpointercapture");
		expect(seen).toEqual({ moves: 1, ended: 1 });
	}
});

test("another pointer, or a touch handing over its capture, leaves the drag going", () => {
	const { surface, seen, send } = dragging();
	send("pointerup", { pointerId: 2 });
	// Bubbling up from the shape the finger hit, which `target` names.
	const shape = new EventTarget();
	const handed = event("lostpointercapture", { pointerId: 1 });
	Object.defineProperty(handed, "target", { value: shape });
	surface.dispatchEvent(handed);
	send("pointermove");
	expect(seen).toEqual({ moves: 1, ended: 0 });
});

test("only the primary button of the primary pointer selects", () => {
	const press = (isPrimary: boolean, button: number) => primary({ isPrimary, button } as PointerEvent);
	expect(press(true, 0)).toBe(true);
	expect(press(true, 2)).toBe(false);
	expect(press(false, 0)).toBe(false);
});

/** Rows of one list, 20 pixels tall, over each other. */
function list(...ids: number[]) {
	const drag: Drag = {};
	const drops: unknown[] = [];
	const rows = ids.map((id) => {
		const effect = new Effect();
		onTestFinished(() => effect.close());
		const child = {};
		const root = Object.assign(new EventTarget(), {
			dataset: {} as DOMStringMap,
			contains: (node: unknown) => node === child,
			getBoundingClientRect: () => ({ top: 0, height: 20 }),
		});
		reorderable(effect, root as never, drag, { id, label: () => "", drop: (...drop) => drops.push([id, ...drop]) });
		const send = (type: string, fields: object = {}) => {
			const sent = event(type, fields);
			root.dispatchEvent(sent);
			return sent;
		};
		const press = (input: boolean) => {
			Object.assign(root, { closest: () => (input ? {} : null) });
			send("pointerdown");
			return send("dragstart");
		};
		return { root, effect, child, send, press };
	});
	return { drag, drops, rows };
}

test("a row lands beside the one it is let go on, and crossing that row's children changes nothing", () => {
	const { drag, drops, rows } = list(1, 2);
	rows[0].press(false);
	expect(rows[1].send("dragover", { clientY: 15 }).defaultPrevented).toBe(true);
	rows[1].send("dragleave", { relatedTarget: rows[1].child });
	expect(rows[1].root.dataset.drop).toBe("below");
	rows[1].send("drop");
	rows[0].send("dragend");
	expect(drops).toEqual([[2, 1, "below"]]);
	expect(drag.id).toBeUndefined();

	rows[0].press(false);
	rows[1].send("dragover", { clientY: 5 });
	rows[1].send("dragleave", { relatedTarget: null });
	expect(rows[1].root.dataset.drop).toBeUndefined();
	rows[1].send("drop");
	expect(drops).toHaveLength(1);
});

test("a slider in a row is not a drag of the row, and a row removed mid-drag ends it", () => {
	const { drag, rows } = list(1, 2);
	expect(rows[0].press(true).defaultPrevented).toBe(true);
	expect(drag.id).toBeUndefined();
	expect(rows[0].press(false).defaultPrevented).toBe(false);
	expect(drag.id).toBe(1);
	rows[0].effect.close();
	expect(drag.id).toBeUndefined();
	// Another list's row knows nothing of it.
	rows[1].press(false);
	expect(list(3).rows[0].send("dragover", { clientY: 5 }).defaultPrevented).toBe(false);
});
