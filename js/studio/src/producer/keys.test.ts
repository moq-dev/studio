import { afterEach, beforeEach, expect, onTestFinished, test } from "bun:test";
import { yieldNow } from "@moq/clock";
import { Effect } from "@moq/signals";
import { connect, Fake, item, state } from "./fake.ts";
import { shortcuts } from "./keys.ts";
import { Studio } from "./studio.ts";

const { document, Element } = globalThis;
beforeEach(() => {
	const page = Object.assign(new EventTarget(), { querySelector: () => null });
	Object.assign(globalThis, { document: page, Element: class {} });
});
afterEach(() => void Object.assign(globalThis, { document, Element }));

async function keyboard(fake = new Fake()) {
	const studio = new Studio(await connect(fake));
	const effect = new Effect();
	onTestFinished(() => effect.close());
	shortcuts(effect, studio);
	const press = (key: string, extra: Partial<KeyboardEvent> = {}) =>
		globalThis.document.dispatchEvent(Object.assign(new Event("keydown"), { key, ...extra }));
	/** Everything sent, once the queue before it is done. */
	const sent = async () => {
		await studio.mixer.undo();
		return fake.commands.slice(0, -1);
	};
	return { studio, press, sent };
}

test("nudges undo together, until another layer is selected or something is undone", async () => {
	const layers = [{ id: 1, name: "A", items: [item(10, "clip"), item(11, "logo")] }];
	const { studio, press, sent } = await keyboard(new Fake(state({ scenes: layers })));
	const select = async (id: number | undefined) => {
		studio.selected.set(id);
		await yieldNow();
	};
	await select(10);
	press("ArrowLeft");
	press("ArrowLeft");
	await select(11);
	// Back again before the first nudge has come to rest.
	await select(10);
	press("ArrowUp");
	press("z", { ctrlKey: true });
	press("ArrowDown");
	const gestures = (await sent()).filter(({ method }) => method === "PATCH").map(({ body }) => body?.gesture);
	const held = gestures.slice(0, -2);
	expect(held.length).toBeGreaterThan(0);
	expect(new Set(held).size).toBe(1);
	expect(new Set([held[0], ...gestures.slice(-2)]).size).toBe(3);
});

test("a locked layer is neither moved nor deleted from the keyboard", async () => {
	const layers = [{ id: 1, name: "A", items: [item(10, "clip", { locked: true })] }];
	const { studio, press, sent } = await keyboard(new Fake(state({ scenes: layers })));
	studio.selected.set(10);
	for (const key of ["Delete", "Backspace", "ArrowUp"]) press(key);
	expect(studio.selected.peek()).toBe(10);
	expect(await sent()).toEqual([]);
});

test("keys that are composing a character mean nothing else", async () => {
	const { studio, press, sent } = await keyboard();
	studio.selected.set(10);
	press("Backspace", { isComposing: true });
	press("z", { ctrlKey: true, altKey: true });
	press("2", { altKey: true });
	expect(await sent()).toEqual([]);
	press("Delete");
	expect(await sent()).toMatchObject([{ method: "POST" }, { method: "DELETE", path: "items/10" }]);
});
