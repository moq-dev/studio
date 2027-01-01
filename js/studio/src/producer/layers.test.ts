import { expect, test } from "bun:test";
import * as fc from "fast-check";
import { dropIndex, gainSlider, LOUD, QUIET, sliderGain } from "./layers.ts";

test("dropping a layer places it next to the target in front-to-back order", () => {
	void fc.assert(
		fc.property(
			fc.integer({ min: 1, max: 100 }),
			fc.nat(),
			fc.nat(),
			fc.constantFrom("above", "below"),
			(size, a, b, side) => {
				const from = a % size;
				const target = b % size;
				const index = dropIndex(from, target, side);
				const list = Array.from({ length: size }, (_, i) => i);
				const expected = list.toReversed();
				if (from !== target) {
					expected.splice(expected.indexOf(from), 1);
					expected.splice(expected.indexOf(target) + Number(side === "below"), 0, from);
				}
				list.splice(from, 1);
				list.splice(index, 0, from);
				expect(list.reverse()).toEqual(expected);
				expect(index).toBeLessThan(size);
				expect(index).toBeGreaterThanOrEqual(0);
			},
		),
	);
});

test("the bottom of the gain slider is silence", () => {
	expect(sliderGain(QUIET)).toBe(0);
	void fc.assert(
		fc.property(fc.integer({ min: QUIET * 10, max: LOUD * 10 }), (step) => {
			expect(gainSlider(sliderGain(step / 10))).toBeCloseTo(step / 10, 10);
		}),
	);
});
