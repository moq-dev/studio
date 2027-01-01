import { expect, onTestFinished, test } from "bun:test";
import { yieldNow } from "@moq/clock";
import { Effect, Signal } from "@moq/signals";
import * as fc from "fast-check";
import { follow, joinColor, splitColor, stepped, within } from "./fields.ts";

/** An input following a value the mixer owns. */
function field(first: string) {
	const effect = new Effect();
	onTestFinished(() => effect.close());
	const mixer = new Signal(first);
	const input = Object.assign(new EventTarget(), { value: "" });
	const entered = follow(
		effect,
		input,
		(effect) => effect.get(mixer),
		(value) => {
			input.value = value;
		},
	);
	const type = (value: string) => {
		input.value = value;
		input.dispatchEvent(new Event("input"));
	};
	return { mixer, input, entered, type };
}

test("a value the mixer refused gives way to the one it has, though that never changed", async () => {
	const { input, entered, type } = field("1920");
	await yieldNow();
	expect(input.value).toBe("1920");
	type("1000");
	const answer = Promise.withResolvers<void>();
	entered(answer.promise);
	await yieldNow();
	expect(input.value).toBe("1000");
	answer.reject(new Error("refused"));
	await yieldNow();
	expect(input.value).toBe("1920");
});

test("news from the mixer waits for whoever is typing, and shows once they leave", async () => {
	const { mixer, input, type } = field("one");
	await yieldNow();
	type("half a ti");
	mixer.set("two");
	await yieldNow();
	expect(input.value).toBe("half a ti");
	input.dispatchEvent(new Event("blur"));
	await yieldNow();
	expect(input.value).toBe("two");
});

test("typing again before the answer keeps what is being typed", async () => {
	const { input, entered, type } = field("one");
	await yieldNow();
	type("two");
	entered(Promise.resolve());
	type("three");
	await yieldNow();
	expect(input.value).toBe("three");
});

test("a number between steps is taken, one past a limit stops there, and no number is none", () => {
	expect(within(12.5, 0, 99)).toBe(12.5);
	expect(within(325, 0, 10_000)).toBe(325);
	expect(within(120, 0, 99)).toBe(99);
	expect(within(-4, 0)).toBe(0);
	expect(within(-4)).toBe(-4);
	expect(within(Number.NaN, 0, 99)).toBeUndefined();
});

test("arrows move to the next step from wherever the number is", () => {
	expect(stepped(300, 50, true)).toBe(350);
	expect(stepped(325, 50, true)).toBe(350);
	expect(stepped(325, 50, false)).toBe(300);
	expect(stepped(1920, 2, false)).toBe(1918);
	expect(stepped(12.5, 1, true)).toBe(13);
});

test("all four color channels survive the picker", () => {
	void fc.assert(
		fc.property(fc.uint8Array({ minLength: 4, maxLength: 4 }), (bytes) => {
			const hex = Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
			const color = `#${bytes[3] === 255 ? hex.slice(0, 6) : hex}`;
			const { rgb, alpha } = splitColor(color);
			expect(alpha).toBe(bytes[3] / 255);
			expect(joinColor(rgb, alpha)).toBe(color);
		}),
	);
});
