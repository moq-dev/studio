/**
 * Labeled inputs bound to a value the mixer owns. Each shows what the mixer
 * says, except while someone is changing it.
 *
 * @module
 */

import type { Effect } from "@moq/signals";
import { gesture } from "../api.ts";
import { h } from "./dom.ts";

/** Reads the value to show, tracking what it depends on. */
export type Read<T> = (effect: Effect) => T;

/** Called with each new value, and what groups one continuous change. */
export type Write<T> = (value: T, gesture: number) => void;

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

/** A bare slider, sending each step as it moves. */
export function range(
	effect: Effect,
	options: Omit<SliderOptions, "format">,
	read: Read<number>,
	write: Write<number>,
) {
	const { label, min, max, step, rest } = options;
	const input = h("input", { type: "range", min, max, step, "aria-label": label });
	let current: number | undefined;
	const show = (value: number) => {
		input.value = String(value);
		input.style.setProperty("--fill", `${((Number(input.value) - min) / (max - min)) * 100}%`);
	};
	input.addEventListener("input", () => {
		current ??= gesture();
		show(Number(input.value));
		write(Number(input.value), current);
	});
	input.addEventListener("change", () => {
		current = undefined;
	});
	if (rest !== undefined) {
		input.title = "Double click to reset";
		input.addEventListener("dblclick", () => {
			show(rest);
			write(rest, gesture());
		});
	}
	effect.run((effect) => {
		const value = read(effect);
		if (current === undefined) show(value);
	});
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

/** A number, sent once it is entered. */
export function number(
	effect: Effect,
	options: { label: string; min?: number; max?: number; step?: number; unit?: string },
	read: Read<number>,
	write: (value: number) => void,
): HTMLElement {
	const { label, min, max, step, unit } = options;
	const input = h("input", { type: "number", min, max, step: step ?? 1, inputmode: "decimal", "aria-label": label });
	let latest = "";
	effect.run((effect) => {
		latest = String(Math.round(read(effect) * 100) / 100);
		if (document.activeElement !== input) input.value = latest;
	});
	let entered = false;
	input.addEventListener("change", () => {
		entered = input.value !== "" && input.checkValidity();
		if (entered) write(input.valueAsNumber);
		else input.value = latest;
	});
	// Show what the mixer said meanwhile, unless it has yet to hear of this.
	input.addEventListener("blur", () => {
		if (!entered) input.value = latest;
		entered = false;
	});
	return row(label, h("span", { class: "number" }, input, unit ? h("span", { class: "unit" }, unit) : undefined));
}

/** A line or a block of text, sent once it is entered, so half a title never airs. */
export function text(
	effect: Effect,
	options: { label: string; rows?: number; placeholder?: string },
	read: Read<string>,
	write: (value: string) => void,
): HTMLElement {
	const { label, rows, placeholder } = options;
	const input = rows ? h("textarea", { rows, placeholder }) : h("input", { type: "text", placeholder });
	effect.run((effect) => {
		const value = read(effect);
		if (document.activeElement !== input) input.value = value;
	});
	input.addEventListener("change", () => write(input.value));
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
	write: (value: T) => void,
): HTMLElement {
	const input = h("select", { "aria-label": label });
	effect.run((effect) => {
		const choices = options(effect);
		input.replaceChildren(...choices.map(([value, label]) => new Option(label, value)));
		input.value = read(effect);
	});
	input.addEventListener("change", () => write(input.value as T));
	return row(label, input);
}

export function toggle(effect: Effect, label: string, read: Read<boolean>, write: (on: boolean) => void): HTMLElement {
	const input = h("input", { type: "checkbox", role: "switch", class: "switch" });
	effect.run((effect) => {
		input.checked = read(effect);
	});
	input.addEventListener("change", () => write(input.checked));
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
export function color(effect: Effect, label: string, read: Read<string>, write: (value: string) => void): HTMLElement {
	const input = h("input", { type: "color", "aria-label": label });
	let alpha = 1;
	effect.run((effect) => {
		const value = splitColor(read(effect));
		alpha = value.alpha;
		if (document.activeElement !== input) input.value = value.rgb;
	});
	input.addEventListener("change", () => write(joinColor(input.value, alpha)));
	const opacity = range(
		effect,
		{ label: `${label} opacity`, min: 0, max: 1, step: 0.05 },
		(effect) => splitColor(read(effect)).alpha,
		() => {},
	);
	opacity.title = "Opacity";
	opacity.addEventListener("change", () => write(joinColor(input.value, Number(opacity.value))));
	return row(label, h("span", { class: "color" }, input, opacity));
}
