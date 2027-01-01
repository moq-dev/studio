/**
 * Labeled inputs bound to a value the mixer owns. Each shows what the mixer
 * says, except while someone is changing it.
 *
 * @module
 */

import { type Effect, Signal } from "@moq/signals";
import { gesture } from "../api.ts";
import { h } from "./dom.ts";
import { clamp } from "./geometry.ts";

/** Reads the value to show, tracking what it depends on. */
export type Read<T> = (effect: Effect) => T;

/** Called with each new value, and what groups one continuous change. */
export type Write<T> = (value: T, gesture: number) => unknown;

/** Sends what was entered. A promise settles once the mixer has taken or refused it. */
export type Enter<T> = (value: T) => unknown;

/**
 * Keep `input` showing what `read` says, except while someone is changing it or
 * the mixer has yet to answer. Hand the result of each entry to the returned
 * function, so one the mixer refused gives way to what it still has.
 */
export function follow<T>(
	effect: Effect,
	input: EventTarget,
	read: Read<T>,
	show: (value: T) => void,
): (sent?: unknown) => void {
	let typing = false;
	let waiting = 0;
	const settled = new Signal(0);
	const settle = () => settled.update((count) => count + 1);
	input.addEventListener("input", () => {
		typing = true;
	});
	// What was typed and never entered.
	input.addEventListener("blur", () => {
		typing = false;
		settle();
	});
	effect.run((effect) => {
		const value = read(effect);
		effect.get(settled);
		if (!typing && waiting === 0) show(value);
	});
	return (sent) => {
		typing = false;
		waiting++;
		const done = () => {
			waiting--;
			settle();
		};
		Promise.resolve(sent).then(done, done);
	};
}

/** The number entered, within its limits, or `undefined` if it is not one. */
export function within(value: number, min = Number.NEGATIVE_INFINITY, max = Number.POSITIVE_INFINITY) {
	return Number.isNaN(value) ? undefined : clamp(value, min, max);
}

function row(label: string, ...controls: Node[]): HTMLElement {
	return h("label", { class: "field" }, h("span", { class: "field-label" }, label), ...controls);
}

export interface SliderOptions {
	label: string;
	min: number;
	max: number;
	step: number;
	/** The value to return to on a double click. */
	rest?: number;
	format: (value: number) => string;
}

/** A bare slider, sending each step as it moves, and `enter` the value it comes to rest on. */
export function range(
	effect: Effect,
	options: Omit<SliderOptions, "format">,
	read: Read<number>,
	write: Write<number>,
	enter?: Enter<number>,
) {
	const { label, min, max, step, rest } = options;
	const input = h("input", { type: "range", min, max, step, "aria-label": label });
	let current: number | undefined;
	const show = (value: number) => {
		input.value = String(value);
		input.style.setProperty("--fill", `${((Number(input.value) - min) / (max - min)) * 100}%`);
	};
	const entered = follow(effect, input, read, show);
	input.addEventListener("input", () => {
		current ??= gesture();
		show(Number(input.value));
		write(Number(input.value), current);
	});
	input.addEventListener("change", () => {
		current = undefined;
		entered(enter?.(Number(input.value)));
	});
	if (rest !== undefined) {
		input.title = "Double click to reset";
		input.addEventListener("dblclick", () => {
			show(rest);
			write(rest, gesture());
		});
	}
	return input;
}

export function slider(effect: Effect, options: SliderOptions, read: Read<number>, write: Write<number>): HTMLElement {
	const output = h("output", { class: "field-value" });
	const input = range(effect, options, read, (value, gesture) => {
		output.value = options.format(value);
		write(value, gesture);
	});
	effect.run((effect) => {
		output.value = options.format(read(effect));
	});
	return row(options.label, input, output);
}

/** The next multiple of `step` above or below `value`, where a number field's arrows go. */
export function stepped(value: number, step: number, up: boolean): number {
	const at = Math.round((value / step) * 1e6) / 1e6;
	return (up ? Math.floor(at) + 1 : Math.ceil(at) - 1) * step;
}

/** A number, sent once it is entered. `step` is what its arrow keys move by, and never refuses one between. */
export function number(
	effect: Effect,
	options: { label: string; min?: number; max?: number; step?: number; unit?: string },
	read: Read<number>,
	write: Enter<number>,
): HTMLElement {
	const { label, min, max, step = 1, unit } = options;
	const input = h("input", { type: "number", min, max, step: "any", inputmode: "decimal", "aria-label": label });
	const entered = follow(effect, input, read, (value) => {
		const shown = String(Math.round(value * 100) / 100);
		if (input.value !== shown) input.value = shown;
	});
	input.addEventListener("change", () => {
		const value = within(input.valueAsNumber, min, max);
		entered(value === undefined ? undefined : write(value));
	});
	input.addEventListener("keydown", (event) => {
		if (event.key !== "ArrowUp" && event.key !== "ArrowDown") return;
		event.preventDefault();
		const value = within(stepped(input.valueAsNumber, step, event.key === "ArrowUp"), min, max);
		if (value === undefined) return;
		input.value = String(value);
		entered(write(value));
	});
	return row(label, h("span", { class: "number" }, input, unit ? h("span", { class: "unit" }, unit) : undefined));
}

/** A line or a block of text, sent once it is entered, so half a title never airs. */
export function text(
	effect: Effect,
	options: { label: string; rows?: number; placeholder?: string },
	read: Read<string>,
	write: Enter<string>,
): HTMLElement {
	const { label, rows, placeholder } = options;
	const input = rows ? h("textarea", { rows, placeholder }) : h("input", { type: "text", placeholder });
	const entered = follow(effect, input, read, (value) => {
		if (input.value !== value) input.value = value;
	});
	input.addEventListener("change", () => entered(write(input.value)));
	input.addEventListener("keydown", (event) => {
		const { key, ctrlKey, metaKey } = event as KeyboardEvent;
		if (key === "Enter" && (!rows || ctrlKey || metaKey)) input.blur();
	});
	const field = row(label, input);
	if (rows) field.classList.add("stacked");
	return field;
}

export function select<T extends string>(
	effect: Effect,
	label: string,
	options: Read<readonly (readonly [value: T, label: string])[]>,
	read: Read<T>,
	write: Enter<T>,
): HTMLElement {
	const input = h("select", { "aria-label": label });
	const entered = follow(
		effect,
		input,
		(effect) => ({ choices: options(effect), value: read(effect) }),
		({ choices, value }) => {
			input.replaceChildren(...choices.map(([value, label]) => new Option(label, value)));
			input.value = value;
		},
	);
	input.addEventListener("change", () => entered(write(input.value as T)));
	return row(label, input);
}

export function toggle(effect: Effect, label: string, read: Read<boolean>, write: Enter<boolean>): HTMLElement {
	const input = h("input", { type: "checkbox", role: "switch", class: "switch" });
	const entered = follow(effect, input, read, (on) => {
		input.checked = on;
	});
	input.addEventListener("change", () => entered(write(input.checked)));
	return row(label, input);
}

/** `#rrggbb` and an opacity, from what the mixer writes. */
export function splitColor(color: string): { rgb: string; alpha: number } {
	return { rgb: color.slice(0, 7), alpha: color.length > 7 ? Number.parseInt(color.slice(7, 9), 16) / 255 : 1 };
}

export function joinColor(rgb: string, alpha: number): string {
	if (alpha >= 1) return rgb;
	return (
		rgb +
		Math.round(alpha * 255)
			.toString(16)
			.padStart(2, "0")
	);
}

/** A color and how opaque it is. The picker sends once it closes or settles. */
export function color(effect: Effect, label: string, read: Read<string>, write: Enter<string>): HTMLElement {
	const input = h("input", { type: "color", "aria-label": label });
	const entered = follow(
		effect,
		input,
		(effect) => splitColor(read(effect)).rgb,
		(rgb) => {
			input.value = rgb;
		},
	);
	// Exactly what the mixer has, which the slider rounds to its own steps.
	let alpha = 1;
	const opacity = range(
		effect,
		{ label: `${label} opacity`, min: 0, max: 1, step: 0.05 },
		(effect) => splitColor(read(effect)).alpha,
		() => {},
		(picked) => {
			alpha = picked;
			const sent = write(joinColor(input.value, picked));
			picking(sent);
			return sent;
		},
	);
	const picking = follow(
		effect,
		opacity,
		(effect) => splitColor(read(effect)).alpha,
		(value) => {
			alpha = value;
		},
	);
	input.addEventListener("change", () => entered(write(joinColor(input.value, alpha))));
	opacity.title = "Opacity";
	return row(label, h("span", { class: "color" }, input, opacity));
}
