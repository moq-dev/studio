import { expect, test } from "bun:test";
import { item, state } from "./fake.ts";
import {
	basename,
	diagnose,
	drawn,
	EMPTY,
	editing,
	guestSources,
	inRoom,
	milliseconds,
	presence,
	reduce,
	type Show,
	same,
	sharing,
	unique,
	withFilter,
} from "./state.ts";

test("an older answer never rolls the show back, and a tick leaves the scenes alone", () => {
	const newest = reduce(EMPTY, { ...state(), revision: 5 });
	expect(reduce(newest, { ...state(), revision: 4, program_scene: 2 })).toBe(newest);

	const { collection: _, ...rest } = { ...state(), revision: 5 };
	const ticked = reduce(newest, { type: "tick", ...rest, live: "live" } as never);
	expect(ticked.live).toBe("live");
	expect(ticked.show).toBe(newest.show as Show);
});

test("durable and operational revisions merge independently", () => {
	const durable = reduce(EMPTY, { ...state(), revision: 5, ops_revision: 5 });
	const operational = reduce(durable, {
		type: "ops",
		ops_revision: 8,
		guests: durable.show?.guests ?? {},
		destinations: [],
		recording: null,
	});
	const health = { frame_time_us: 1, gpu_copies: 1, encoder_load: 1, render_error: null };
	const stale = reduce(operational, {
		...state(),
		revision: 4,
		ops_revision: 6,
		health,
		peak_audio_levels: { stale: 1 },
	});
	expect(stale.show?.revision).toBe(5);
	expect(stale.show?.ops_revision).toBe(8);
	expect(stale.health).not.toEqual(health);
	expect(stale.levels).toEqual({});

	const sameDurable = reduce(operational, {
		...state(),
		revision: 5,
		ops_revision: 6,
		guests: {},
	} as never);
	expect(sameDurable.show?.revision).toBe(5);
	expect(sameDurable.show?.ops_revision).toBe(8);
	expect(sameDurable.show?.guests).toBe(operational.show?.guests);
});

test("scene id zero remains a valid off-air editing target", () => {
	const show = state({ scenes: [{ id: 0, name: "zero", items: [] }] }) as Show;
	show.program_scene = 1;
	show.off_air_scene = 0;
	expect(editing(show)?.id).toBe(0);
});

test("identical telemetry keeps derived object identity", () => {
	const first = reduce(EMPTY, state());
	const same = reduce(first, { type: "tick", ...state() } as never);
	expect(same).toBe(first);
	expect(same.conditions).toBe(first.conditions);
	expect(same.health).toBe(first.health);
});

test("a guest goes from invited to the greenroom to air, and off again when removed", () => {
	const show = state() as Show;
	expect(guestSources(show, "Grace")).toEqual({ camera: "Grace", screen: undefined });
	expect(presence(show, "Grace")).toBe("waiting");
	expect(presence({ ...show, guests: { Grace: { ...show.guests.Grace, camera: false } } }, "Grace")).toBe("invited");
	expect(presence({ ...show, guests: { Grace: { ...show.guests.Grace, removed: true } } }, "Grace")).toBe("removed");

	const [a, b] = show.collection.scenes;
	const seen = (scenes: typeof show.collection.scenes) => ({ ...show, collection: { ...show.collection, scenes } });
	expect(presence(seen([{ ...a, items: [item(11, "Grace")] }, b]), "Grace")).toBe("air");
	// In a scene nobody is watching, they still wait.
	expect(presence(seen([a, { ...b, items: [item(11, "Grace")] }]), "Grace")).toBe("waiting");
	// Heard without being seen is on air too.
	const audio = { Grace: { heard: true, gain: 1, muted: false } };
	expect(presence({ ...show, collection: { ...show.collection, audio } }, "Grace")).toBe("air");
});

test("what is drawn follows nested scenes, skips hidden layers, and survives a cycle", () => {
	const show = state({
		scenes: [
			{ id: 1, name: "A", items: [item(1, "nest"), item(2, "logo", { visible: false })] },
			{ id: 2, name: "B", items: [item(3, "clip"), item(4, "back")] },
		],
		sources: {
			nest: { kind: "scene", scene: "B" },
			back: { kind: "scene", scene: "A" },
			clip: { kind: "media", path: "clip.mp4" },
		},
	}) as Show;
	expect([...drawn(show, show.collection.scenes[0].items)].sort()).toEqual(["back", "clip", "nest"]);
});

test("reads the mixer's durations, and names things people can tell apart", () => {
	expect(milliseconds("1s 500ms")).toBe(1500);
	expect(milliseconds("80ms")).toBe(80);
	expect(milliseconds(undefined)).toBe(0);
	expect(unique("Title", ["Title", "Title 2"])).toBe("Title 3");
	expect(basename("/media/intro.final.mp4")).toBe("intro.final");
});

test("replacing one filter keeps the others and their order", () => {
	const filters = [
		{ kind: "opacity", amount: 0.5 },
		{ kind: "drop_shadow", x: 0, y: 4, blur: 8, color: "#000000" },
	] as const;
	expect(withFilter(filters, "opacity", { kind: "opacity", amount: 1 })).toEqual([
		{ kind: "opacity", amount: 1 },
		filters[1],
	]);
	expect(withFilter(filters, "opacity", undefined)).toEqual([filters[1]]);
});

test("health says a frame took too long for the canvas", () => {
	const health = { frame_time_us: 20_000, gpu_copies: 0, encoder_load: 0, render_error: null };
	expect(diagnose(health, { width: 1920, height: 1080, framerate: 30 }).level).toBe("good");
	expect(diagnose(health, { width: 1920, height: 1080, framerate: 60 }).level).toBe("bad");
	expect(diagnose(undefined, undefined).level).toBe("warn");
});

test("a removed guest shares nothing to place", () => {
	const show = state() as Show;
	expect(sharing(show, "Grace")).toEqual({ camera: "Grace", screen: undefined });
	const gone = { ...show, guests: { Grace: { ...show.guests.Grace, removed: true } } };
	expect(sharing(gone, "Grace")).toEqual({});
	expect(sharing(show, "Nobody")).toEqual({});
});

test("values are the same only with the same fields and the same shape", () => {
	expect(same({ a: [1, { b: null }] }, { a: [1, { b: null }] })).toBe(true);
	expect(same({ a: undefined }, { b: undefined })).toBe(false);
	expect(same([], {})).toBe(false);
	expect(same({ 0: "a" }, ["a"])).toBe(false);
});

test("a guest sharing only their screen still holds their name", () => {
	const show = state() as Show;
	const as = (change: object) => ({ ...show, guests: { Grace: { ...show.guests.Grace, ...change } } });
	expect(inRoom(as({ camera: false, screen: true }), "Grace")).toBe(true);
	expect(inRoom(as({ camera: false }), "Grace")).toBe(false);
	expect(inRoom(as({ removed: true }), "Grace")).toBe(false);
	expect(inRoom(show, "Nobody")).toBe(false);
});
