import { expect, test } from "bun:test";
import { open } from "./devices.ts";

const failure = (name: string) => Object.assign(new Error(name), { name });

test("a picked camera that was unplugged gives way to the default one", async () => {
	let camera: string | undefined = "gone";
	const asked: unknown[] = [];
	const stream = {} as MediaStream;
	const media = {
		getUserMedia: async (wanted?: MediaStreamConstraints) => {
			asked.push(wanted?.video);
			if (camera) throw failure("OverconstrainedError");
			return stream;
		},
	};
	const refresh = async () => {
		camera = undefined;
	};
	expect(await open(media, () => ({ video: { deviceId: camera } }), refresh)).toBe(stream);
	expect(asked).toEqual([{ deviceId: "gone" }, { deviceId: undefined }]);
});

test("a refused permission is not asked for twice", async () => {
	let asked = 0;
	const media = {
		getUserMedia: async () => {
			asked++;
			throw failure("NotAllowedError");
		},
	};
	await expect(
		open(
			media,
			() => ({ video: true }),
			async () => {},
		),
	).rejects.toThrow("NotAllowedError");
	expect(asked).toBe(1);
});
