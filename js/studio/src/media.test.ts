// Browser-only media constructors are replaced here. Exercise the actual
// preview and guest wiring, signals, MoQ origins and token tracks in Bun.
import { expect, mock, onTestFinished, test } from "bun:test";
import { yieldNow } from "@moq/clock";
import * as Net from "@moq/net";
import { Signal } from "@moq/signals";
import type { Private } from "./producer/preview.ts";

const original = { ...Net };
class Connection {
	static Dials = class {
		async next() {
			return undefined;
		}
	};
	static latest: Connection;
	reader = new Net.Origin.Producer();
	origin = new Signal(this.reader);
	status = new Signal("connected");
	error = new Signal<Error | undefined>(undefined);
	options: { url: URL; tokens: Signal<readonly string[]> };
	constructor(options: Connection["options"]) {
		this.options = options;
		Connection.latest = this;
	}
	close = mock(() => this.reader.close());
}

class Player {
	static latest: Player;
	name: Signal<string> | string;
	renderer = { painted: new Signal<number | undefined>(undefined), out: { error: new Signal(undefined) } };
	video = { out: { error: new Signal<Error | undefined>(undefined) } };
	broadcast = { out: { status: new Signal("live") } };
	constructor({ name }: { name: Player["name"] }) {
		this.name = name;
		Player.latest = this;
	}
	close = mock(() => {});
}

function device() {
	return { enabled: new Signal(false), source: { device: { preferred: new Signal<string | undefined>(undefined) } } };
}
class Local {
	camera = device();
	microphone = device();
	close = mock(() => {});
}

// bun test --isolate keeps these module doubles local to this file.
mock.module("@moq/net", () => ({ ...original, Connection }));
mock.module("@moq/watch", () => ({ Player }));
mock.module("@moq/room", () => ({ Local }));
const { watch } = await import("./producer/player.ts");
const { Session } = await import("./join/session.ts");

test("preview starts on program, follows the route and gives a failed renderer back to JPEGs", async () => {
	const offer: Private = {
		mode: "moq",
		program: "program",
		off_air: "off-air",
		url: "/api/v1/moq",
		token: "read-only",
		frame: "frame",
	};
	const start = watch({} as HTMLCanvasElement, new Signal(true), new URL("https://box.test/studio"));
	const playback = start(offer, async () => offer);
	onTestFinished(() => playback.close());
	const player = Player.latest;
	const connection = Connection.latest;
	expect(connection.options.url.href).toBe("https://box.test/studio/api/v1/moq");
	const name = player.name as Signal<string>;
	expect(name.peek()).toBe("program");
	await yieldNow();
	expect(playback.ready.peek()).toBe(false);
	player.renderer.painted.set(1);
	await yieldNow();
	expect(playback.ready.peek()).toBe(true);
	playback.switch?.("off-air");
	expect(name.peek()).toBe("off-air");
	player.video.out.error.set(new Error("decoder failed"));
	await yieldNow();
	expect(playback.ready.peek()).toBe(false);
	playback.close();
	playback.close();
	expect(connection.close).toHaveBeenCalledTimes(1);
	expect(player.close).toHaveBeenCalledTimes(1);
});

test("guest preferences, generation-scoped renewal and return playback share one session", async () => {
	const link = { url: new URL("https://relay.test/guests"), name: "Alice", jwt: "first", generation: 3 };
	const renewed = Promise.withResolvers<string>();
	const session = new Session(link, {
		preferences: { cameraEnabled: true, microphoneEnabled: false, cameraId: "camera", microphoneId: "mic" },
		onRenew: (link) => renewed.resolve(link.jwt),
	});
	onTestFinished(() => session.close());
	const connection = Connection.latest;
	expect(connection.options.url.href).toBe("https://relay.test/guests");
	expect(connection.options.tokens.peek()).toEqual(["first"]);
	expect(Player.latest.name).toBe(".return/Alice/3");
	expect(session.local.camera.enabled.peek()).toBe(true);
	expect(session.local.microphone.enabled.peek()).toBe(false);
	expect(session.local.camera.source.device.preferred.peek()).toBe("camera");
	expect(session.local.microphone.source.device.preferred.peek()).toBe("mic");
	const publication = connection.reader.route(Net.Path.from(".renew/Alice/3"), { hidden: true });
	const track = publication.broadcast.createTrack("token");
	if (!track) throw new Error("duplicate token track");
	track.writeFrame({ payload: new TextEncoder().encode("second"), timestamp: Net.Time.Timestamp.unscaled(0) });
	publication.announce();
	expect(await renewed.promise).toBe("second");
	expect(link.jwt).toBe("second");
	expect(connection.options.tokens.peek()).toEqual(["second"]);
	session.close();
	session.close();
	expect(connection.close).toHaveBeenCalledTimes(1);
	expect(Player.latest.close).toHaveBeenCalledTimes(1);
	expect(session.local.close).toHaveBeenCalledTimes(1);
});
