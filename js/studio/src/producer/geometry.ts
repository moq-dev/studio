/**
 * Moving, resizing, cropping, and fitting layers, in canvas pixels.
 *
 * @module
 */

import type { Crop, Rect } from "./state.ts";

export interface Size {
	width: number;
	height: number;
}

/** A corner or edge, by compass point. */
export type Handle = "nw" | "n" | "ne" | "e" | "se" | "s" | "sw" | "w";

export const HANDLES: readonly Handle[] = ["nw", "n", "ne", "e", "se", "s", "sw", "w"];

/** The smallest side a drag leaves, so a layer can always be grabbed again. */
export const MIN_SIDE = 16;

export const UNCROPPED: Crop = { left: 0, top: 0, right: 0, bottom: 0 };

/** `value` between `low` and `high`. `low` wins when rounding leaves `high` a hair below it. */
export const clamp = (value: number, low: number, high: number) => Math.max(Math.min(value, high), low);

/** The largest rectangle shaped like `size`, centered in `box`. */
export function fit(box: Rect, size: Size): Rect {
	const scale = Math.min(box.width / size.width, box.height / size.height);
	const width = size.width * scale;
	const height = size.height * scale;
	return { x: box.x + (box.width - width) / 2, y: box.y + (box.height - height) / 2, width, height };
}

/** Whole pixels, which keep edges sharp. */
export function round(rect: Rect): Rect {
	const side = (length: number) => Math.max(1, Math.round(length));
	return { x: Math.round(rect.x), y: Math.round(rect.y), width: side(rect.width), height: side(rect.height) };
}

/**
 * `rect` with `handle` dragged by `dx`, `dy`. The opposite corner or edge stays
 * put. With `keep`, so does its shape.
 */
export function resize(rect: Rect, handle: Handle, dx: number, dy: number, keep: boolean): Rect {
	const west = handle.includes("w");
	const east = handle.includes("e");
	const north = handle.includes("n");
	const south = handle.includes("s");
	let width = rect.width + (east ? dx : west ? -dx : 0);
	let height = rect.height + (south ? dy : north ? -dy : 0);

	if (keep && rect.width > 0 && rect.height > 0) {
		const across = width / rect.width;
		const down = height / rect.height;
		// A corner follows whichever side the pointer pulled further.
		let scale = east || west ? across : down;
		if ((east || west) && (north || south)) {
			scale = Math.abs(across - 1) > Math.abs(down - 1) ? across : down;
		}
		scale = Math.max(scale, MIN_SIDE / Math.min(rect.width, rect.height));
		width = rect.width * scale;
		height = rect.height * scale;
	} else {
		width = Math.max(width, MIN_SIDE);
		height = Math.max(height, MIN_SIDE);
	}

	// An edge grows the other side evenly around the middle.
	const x = west ? rect.x + rect.width - width : east ? rect.x : rect.x + (rect.width - width) / 2;
	const y = north ? rect.y + rect.height - height : south ? rect.y : rect.y + (rect.height - height) / 2;
	return { x, y, width, height };
}

/** `rect` and `crop` with `handle` trimming the picture, which stays where it is. */
export function trim(rect: Rect, crop: Crop, handle: Handle, dx: number, dy: number): { rect: Rect; crop: Crop } {
	const axis = (
		start: number,
		length: number,
		before: number,
		after: number,
		moved: { before?: number; after?: number },
	) => {
		// The whole picture's length, of which this much must stay in view.
		const whole = length / (1 - before - after);
		const least = Math.min(MIN_SIDE, length) / whole;
		if (moved.before !== undefined) {
			const next = clamp(before + moved.before / whole, 0, 1 - after - least);
			return { start: start + (next - before) * whole, length: whole * (1 - next - after), before: next, after };
		}
		if (moved.after !== undefined) {
			const next = clamp(after - moved.after / whole, 0, 1 - before - least);
			return { start, length: whole * (1 - before - next), before, after: next };
		}
		return { start, length, before, after };
	};
	const across = axis(rect.x, rect.width, crop.left, crop.right, {
		before: handle.includes("w") ? dx : undefined,
		after: handle.includes("e") ? dx : undefined,
	});
	const down = axis(rect.y, rect.height, crop.top, crop.bottom, {
		before: handle.includes("n") ? dy : undefined,
		after: handle.includes("s") ? dy : undefined,
	});
	return {
		rect: { x: across.start, y: down.start, width: across.length, height: down.length },
		crop: { left: across.before, right: across.after, top: down.before, bottom: down.after },
	};
}

/** `crop` with `side` trimmed by `amount`, as far as leaves something of the picture in view. */
export function cropSide(crop: Crop, side: keyof Crop, amount: number): Crop {
	const opposite = { left: "right", right: "left", top: "bottom", bottom: "top" } as const;
	return { ...crop, [side]: clamp(amount, 0, 0.99 - crop[opposite[side]]) };
}

/** `rect` once `crop` becomes `next`, with the picture staying where it is and as large. */
export function recrop(rect: Rect, crop: Crop, next: Crop): Rect {
	const width = rect.width / (1 - crop.left - crop.right);
	const height = rect.height / (1 - crop.top - crop.bottom);
	return {
		x: rect.x + (next.left - crop.left) * width,
		y: rect.y + (next.top - crop.top) * height,
		width: width * (1 - next.left - next.right),
		height: height * (1 - next.top - next.bottom),
	};
}

/** Lines a dragged layer lined up with. */
export interface Guides {
	x?: number;
	y?: number;
}

/**
 * `rect` nudged so an edge or its middle lines up with an edge or the middle of
 * `canvas` or one of `others`, when within `reach`.
 */
export function snap(rect: Rect, canvas: Size, others: readonly Rect[], reach: number): { rect: Rect; guides: Guides } {
	const boxes = [{ x: 0, y: 0, ...canvas }, ...others];
	const nearest = (start: number, length: number, lines: number[]) => {
		let best: { by: number; line: number } | undefined;
		for (const line of lines) {
			for (const edge of [start, start + length / 2, start + length]) {
				const by = line - edge;
				if (Math.abs(by) <= reach && (!best || Math.abs(by) < Math.abs(best.by))) best = { by, line };
			}
		}
		return best;
	};
	const x = nearest(
		rect.x,
		rect.width,
		boxes.flatMap((box) => [box.x, box.x + box.width / 2, box.x + box.width]),
	);
	const y = nearest(
		rect.y,
		rect.height,
		boxes.flatMap((box) => [box.y, box.y + box.height / 2, box.y + box.height]),
	);
	return {
		rect: { ...rect, x: rect.x + (x?.by ?? 0), y: rect.y + (y?.by ?? 0) },
		guides: { x: x?.line, y: y?.line },
	};
}

/** Where a new layer of `size` goes: over the whole canvas as a scene's first picture, then as an inset. */
export function place(canvas: Size, size: Size, first: boolean): Rect {
	if (first) return round(fit({ x: 0, y: 0, ...canvas }, size));
	const box = { width: canvas.width * 0.4, height: canvas.height * 0.4 };
	return round(fit({ x: (canvas.width - box.width) / 2, y: (canvas.height - box.height) / 2, ...box }, size));
}

/** Where a lower third of `size` goes: its own size, low on the left, no wider than the safe area. */
export function lowerThird(canvas: Size, size: Size): Rect {
	const margin = canvas.width * 0.05;
	const scale = Math.min(1, (canvas.width - margin * 2) / size.width);
	const width = size.width * scale;
	const height = size.height * scale;
	return round({ x: margin, y: canvas.height * 0.92 - height, width, height });
}
