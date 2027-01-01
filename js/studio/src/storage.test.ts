import { afterEach, expect, test } from "bun:test";
import { local } from "./storage.ts";

const before = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
afterEach(() => {
	if (before) Object.defineProperty(globalThis, "localStorage", before);
	else Reflect.deleteProperty(globalThis, "localStorage");
});

test("storage the browser denies remembers nothing, and breaks nothing", () => {
	Object.defineProperty(globalThis, "localStorage", {
		configurable: true,
		get: () => {
			throw new DOMException("denied", "SecurityError");
		},
	});
	local.setItem("name", "Ada");
	local.removeItem("name");
	expect(local.getItem("name")).toBeNull();
});
