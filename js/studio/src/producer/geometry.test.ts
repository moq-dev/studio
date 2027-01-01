import { expect, test } from "bun:test";
import * as fc from "fast-check";
import {
	cropSide,
	fit,
	HANDLES,
	lowerThird,
	MIN_SIDE,
	place,
	recrop,
	resize,
	snap,
	trim,
	UNCROPPED,
} from "./geometry.ts";

const side = fc.integer({ min: MIN_SIDE, max: 4000 });
const at = fc.integer({ min: -4000, max: 4000 });
const rect = fc.record({ x: at, y: at, width: side, height: side });
const handle = fc.constantFrom(...HANDLES);
const EPSILON = 1e-6;

test("a swapped source fits whole inside the old box, centered and undistorted", () => {
	expect(fit({ x: 100, y: 100, width: 400, height: 400 }, { width: 1920, height: 1080 })).toEqual({
		x: 100,
		y: 187.5,
		width: 400,
		height: 225,
	});
	void fc.assert(
		fc.property(rect, side, side, (box, width, height) => {
			const inside = fit(box, { width, height });
			expect(inside.width / inside.height).toBeCloseTo(width / height, 6);
			expect(inside.width).toBeLessThanOrEqual(box.width + EPSILON);
			expect(inside.height).toBeLessThanOrEqual(box.height + EPSILON);
			expect(inside.x + inside.width / 2).toBeCloseTo(box.x + box.width / 2, 6);
			expect(inside.y + inside.height / 2).toBeCloseTo(box.y + box.height / 2, 6);
		}),
	);
});

test("resizing holds the far side still, keeps the shape when asked, and never loses the layer", () => {
	void fc.assert(
		fc.property(rect, handle, at, at, fc.boolean(), (from, handle, dx, dy, keep) => {
			const to = resize(from, handle, dx, dy, keep);
			expect(Math.min(to.width, to.height)).toBeGreaterThanOrEqual(MIN_SIDE - EPSILON);
			if (keep) expect(to.width / to.height).toBeCloseTo(from.width / from.height, 6);
			if (handle.includes("w")) expect(to.x + to.width).toBeCloseTo(from.x + from.width, 6);
			if (handle.includes("e")) expect(to.x).toBeCloseTo(from.x, 6);
			if (handle.includes("n")) expect(to.y + to.height).toBeCloseTo(from.y + from.height, 6);
			if (handle.includes("s")) expect(to.y).toBeCloseTo(from.y, 6);
		}),
	);
});

test("cropping leaves every remaining pixel where it was, and can be undone by dragging back", () => {
	void fc.assert(
		fc.property(rect, handle, at, at, (from, handle, dx, dy) => {
			const { rect: to, crop } = trim(from, UNCROPPED, handle, dx, dy);
			for (const edge of Object.values(crop)) {
				expect(edge).toBeGreaterThanOrEqual(0);
				expect(edge).toBeLessThan(1);
			}
			// Undo the crop on paper: the whole picture must be exactly the one before it.
			const width = to.width / (1 - crop.left - crop.right);
			const height = to.height / (1 - crop.top - crop.bottom);
			expect(width).toBeCloseTo(from.width, 4);
			expect(height).toBeCloseTo(from.height, 4);
			expect(to.x - crop.left * width).toBeCloseTo(from.x, 4);
			expect(to.y - crop.top * height).toBeCloseTo(from.y, 4);
		}),
	);
});

test("typing a crop, or resetting one, agrees with dragging it", () => {
	void fc.assert(
		fc.property(rect, handle, at, at, (from, handle, dx, dy) => {
			const { rect: to, crop } = trim(from, UNCROPPED, handle, dx, dy);
			const typed = recrop(from, UNCROPPED, crop);
			const reset = recrop(to, crop, UNCROPPED);
			for (const side of ["x", "y", "width", "height"] as const) {
				expect(typed[side]).toBeCloseTo(to[side], 4);
				expect(reset[side]).toBeCloseTo(from[side], 4);
			}
		}),
	);
});

test("snapping moves a layer no further than its reach, onto the line it shows", () => {
	const canvas = { width: 1920, height: 1080 };
	expect(snap({ x: 5, y: 300, width: 100, height: 100 }, canvas, [], 8)).toEqual({
		rect: { x: 0, y: 300, width: 100, height: 100 },
		guides: { x: 0, y: undefined },
	});
	void fc.assert(
		fc.property(rect, fc.array(rect, { maxLength: 4 }), (from, others) => {
			const { rect: to, guides } = snap(from, canvas, others, 8);
			expect(Math.abs(to.x - from.x)).toBeLessThanOrEqual(8);
			expect(Math.abs(to.y - from.y)).toBeLessThanOrEqual(8);
			if (guides.x !== undefined) {
				const gaps = [to.x, to.x + to.width / 2, to.x + to.width].map((edge) =>
					Math.abs(edge - (guides.x ?? 0)),
				);
				expect(Math.min(...gaps)).toBeLessThan(EPSILON);
			}
		}),
	);
});

test("new layers land on the canvas: the first over all of it, later ones and titles inset", () => {
	const canvas = { width: 1920, height: 1080 };
	expect(place(canvas, { width: 1280, height: 720 }, true)).toEqual({ x: 0, y: 0, ...canvas });
	expect(place(canvas, { width: 1280, height: 720 }, false)).toEqual({ x: 576, y: 324, width: 768, height: 432 });
	expect(lowerThird(canvas, { width: 400, height: 100 })).toEqual({ x: 96, y: 894, width: 400, height: 100 });
	expect(lowerThird(canvas, { width: 5000, height: 100 }).width).toBe(1728);
});

test("no crop is ever negative, however a side rounds or however far the opposite one is trimmed", () => {
	const fraction = fc.double({ min: 0, max: 0.999, noNaN: true });
	const crops = fc
		.record({ left: fraction, top: fraction, right: fraction, bottom: fraction })
		.filter((crop) => crop.left + crop.right < 0.999 && crop.top + crop.bottom < 0.999);
	const small = fc.record({ x: at, y: at, width: fc.integer({ min: 1, max: 40 }), height: side });
	const sides = fc.constantFrom("left", "top", "right", "bottom");
	const valid = (crop: typeof UNCROPPED) => {
		for (const edge of Object.values(crop)) expect(edge).toBeGreaterThanOrEqual(0);
		expect(crop.left + crop.right).toBeLessThan(1);
		expect(crop.top + crop.bottom).toBeLessThan(1);
	};
	void fc.assert(
		fc.property(small, crops, handle, at, at, (from, crop, handle, dx, dy) =>
			valid(trim(from, crop, handle, dx, dy).crop),
		),
	);
	void fc.assert(
		fc.property(crops, sides, fc.double({ min: -1, max: 2, noNaN: true }), (crop, side, amount) =>
			valid(cropSide(crop, side, amount)),
		),
	);
	// A layer already at its smallest, trimmed on the far side, where the room left rounds below zero.
	expect(trim({ x: 0, y: 0, width: 16, height: 90 }, { ...UNCROPPED, right: 0.9 }, "w", 5, 0).crop.left).toBe(0);
	expect(cropSide({ ...UNCROPPED, right: 0.998 }, "left", 0.1).left).toBe(0);
});

test("dragging an already cropped layer agrees with typing the crop at any layer size", () => {
	const length = fc.integer({ min: 1, max: 4000 });
	const box = fc.record({ x: at, y: at, width: length, height: length });
	// The mixer sends f32 edges. Include subpixel layers and nearly closed crops.
	const fraction = fc.float({ min: 0, max: 1, noNaN: true });
	const pair = fc.tuple(fraction, fraction).filter(([a, b]) => a + b < 1 && a + b > 0);
	void fc.assert(
		fc.property(box, pair, pair, handle, at, at, (from, [left, right], [top, bottom], edge, dx, dy) => {
			const initial = { left, right, top, bottom };
			const { rect: to, crop } = trim(from, initial, edge, dx, dy);
			expect(crop.left + crop.right).toBeLessThan(1);
			expect(crop.top + crop.bottom).toBeLessThan(1);
			expect(Math.min(...Object.values(crop))).toBeGreaterThanOrEqual(0);
			const typed = recrop(from, initial, crop);
			const reset = recrop(to, crop, initial);
			for (const side of ["x", "y", "width", "height"] as const) {
				expect(typed[side]).toBeCloseTo(to[side], 4);
				expect(reset[side]).toBeCloseTo(from[side], 4);
			}
			if (edge.includes("w")) expect(to.x + to.width).toBeCloseTo(from.x + from.width, 4);
			if (edge.includes("n")) expect(to.y + to.height).toBeCloseTo(from.y + from.height, 4);
		}),
	);
});
