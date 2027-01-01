import { expect, onTestFinished, spyOn, test } from "bun:test";
import { yieldNow } from "@moq/clock";
import { Effect, Signal } from "@moq/signals";
import { Window } from "happy-dom";
import { keyed } from "./dom.ts";
import { connect, Fake } from "./fake.ts";
import { host } from "./host.ts";
import { inspector } from "./inspector.ts";
import { Studio } from "./studio.ts";

function page() {
	const saved = { document: globalThis.document, Option: globalThis.Option };
	const window = new Window();
	// happy-dom supports option elements but lacks their shorthand constructor.
	function Option(label: string, value: string) {
		const option = window.document.createElement("option");
		option.textContent = label;
		option.value = value;
		return option;
	}
	Object.assign(globalThis, { document: window.document, Option });
	const effect = new Effect();
	onTestFinished(() => {
		effect.close();
		window.close();
		Object.assign(globalThis, saved);
	});
	return effect;
}

test("keyed keeps focused rows, moves existing nodes and closes each retired scope once", async () => {
	const effect = page();
	const parent = document.createElement("div");
	document.body.append(parent);
	const rows = new Signal([
		{ id: 1, value: "a" },
		{ id: 2, value: "b" },
	]);
	const closed: number[] = [];
	keyed(
		effect,
		parent,
		(e) => e.get(rows),
		(row) => row.id,
		(e, row) => {
			const input = document.createElement("input");
			const id = row.peek().id;
			e.cleanup(() => closed.push(id));
			e.run((e) => {
				input.value = e.get(row).value;
			});
			return input;
		},
	);
	await yieldNow();
	const [a, b] = Array.from(parent.querySelectorAll("input"));
	a.focus();
	rows.set([
		{ id: 1, value: "changed" },
		{ id: 2, value: "b" },
	]);
	await yieldNow();
	expect(document.activeElement).toBe(a);
	expect(a.value).toBe("changed");
	rows.set(rows.peek().toReversed());
	await yieldNow();
	expect(parent.firstElementChild).toBe(b);
	expect(parent.lastElementChild).toBe(a);
	rows.set([rows.peek()[0]]);
	await yieldNow();
	expect(closed).toEqual([1]);
	effect.close();
	expect(parent.childElementCount).toBe(0);
	expect(closed).toEqual([1, 2]);
});

test("host refuses a name already publishing before inviting or opening devices", async () => {
	const effect = page();
	const fake = new Fake();
	const studio = new Studio(await connect(fake));
	const notify = spyOn(studio, "notify").mockImplementation(() => {});
	const panel = host(effect, studio);
	const form = panel.querySelector("form");
	const input = form?.querySelector("input");
	if (!form || !input) throw new Error("missing host form");
	input.value = " Grace ";
	form.requestSubmit();
	expect(notify).toHaveBeenCalledWith(expect.stringContaining("already in the room"));
	expect(fake.commands).toEqual([]);
	expect(studio.hosting.peek()).toBe(false);
});

test("inspector follows selection, disables impossible moves and clears deleted layers", async () => {
	const effect = page();
	const fake = new Fake();
	const studio = new Studio(await connect(fake));
	const panel = inspector(effect, studio);
	studio.selected.set(20);
	await yieldNow();
	expect(panel.querySelector(".selection strong")?.textContent).toBe("logo");
	expect(panel.querySelector(".warning")).not.toBeNull();
	for (const label of ["Bring forward", "Send backward"]) {
		expect(panel.querySelector<HTMLButtonElement>(`button[title="${label}"]`)?.disabled).toBe(true);
	}
	fake.state = { ...fake.state, revision: 1, collection: { ...fake.state.collection, top: [] } };
	fake.push();
	await yieldNow();
	expect(panel.querySelector(".selection")).toBeNull();
	expect(panel.querySelector<HTMLElement>(".empty")?.hidden).toBe(false);
});
