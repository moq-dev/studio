/**
 * The join page: a guest opens the studio's link and publishes their camera,
 * microphone, and screen into the studio's room, following moq-room's
 * `{name}/camera.hang` and `{name}/screen.hang`, and plays the show the studio
 * sends back.
 *
 * @module
 */

import * as Net from "@moq/net";
import * as Publish from "@moq/publish";
import { Local } from "@moq/room";
import { Effect, Signal } from "@moq/signals";
import * as Watch from "@moq/watch";
import * as Feed from "./feed.ts";
import type { Link } from "./link.ts";
import { element, fail, forget, read, remember } from "./page.ts";
import * as Renew from "./renew.ts";

/** Where the fragment is kept once it leaves the address bar, so a reload rejoins. */
const STORED = "moq-studio-join";

/** Why a device ended, in words the guest can act on. */
function endMessage(end: Publish.Source.End): string {
	switch (end.reason) {
		case "dismissed":
			return "permission was refused";
		case "stopped":
			return "the device stopped";
		case "error":
			return end.error.message;
	}
}

/** Publish into the room until the guest leaves. Returns how to leave. */
function join(link: Link): () => void {
	const signals = new Effect();
	// The token rides SETUP rather than the URL, and each renewal replaces it in band.
	const tokens = new Signal<readonly string[]>([link.jwt]);
	const connection = new Net.Connection({ url: link.url, versions: [Renew.VERSION], tokens, enabled: true });
	signals.cleanup(() => connection.close());

	const renewal = Renew.follow(connection.origin, Renew.path(link.name, link.generation), (jwt) => {
		tokens.set([jwt]);
		// So joining again, or a reload, uses the newest token once the link's has expired.
		link.jwt = jwt;
		remember(STORED, link);
	});
	signals.cleanup(() => renewal.close());

	// The program, with everyone's sound but the guest's own, so they hear no echo of themselves.
	const show = new Watch.Player({
		origin: connection.origin,
		name: Feed.path(link.name, link.generation),
		// Claim the guest's receive rate, so the player drops to the half size their link can carry.
		viewer: { viewers: connection.viewers },
		video: { canvas: element<HTMLCanvasElement>("show") },
	});
	signals.cleanup(() => show.close());

	const local = new Local({
		origin: connection.origin,
		bandwidth: connection.allocator,
		identity: Net.Path.from(link.name),
		enabled: true,
		camera: { enabled: true },
		microphone: { enabled: true },
		user: { id: link.name, name: link.name },
	});
	signals.cleanup(() => local.close());

	const preview = new Publish.Preview.Renderer({
		canvas: element<HTMLCanvasElement>("preview"),
		frames: local.camera.capture.out.frames,
		display: local.camera.capture.out.display,
		flip: true,
	});
	signals.cleanup(() => preview.close());

	// A refused permission or a missing device leaves the toggle on with nothing sent, so say so.
	signals.run((effect) => {
		const failures = [
			["camera", effect.get(local.camera.source.out.state)],
			["microphone", effect.get(local.microphone.source.out.state)],
		] as const;
		const messages = failures.flatMap(([device, state]) =>
			state.kind === "ended" ? [`No ${device}: ${endMessage(state)}`] : [],
		);
		const share = effect.get(local.screen.source.out.state);
		if (effect.get(local.screen.enabled) && share.kind === "ended") {
			// Closing the picker gives no reason beyond being dismissed.
			messages.push(
				share.reason === "dismissed"
					? "No screen shared: pick one in the browser's prompt, or turn Share screen off."
					: `No screen shared: ${endMessage(share)}`,
			);
		}
		const capture = element("capture");
		capture.textContent = messages.join(" ");
		capture.hidden = messages.length === 0;
	});

	signals.run((effect) => {
		const status = effect.get(connection.status);
		element("status").textContent = status.charAt(0).toUpperCase() + status.slice(1);
		element("status-dot").className = `dot ${status}`;
		const error = effect.get(connection.error);
		if (error) fail(error);
	});

	const toggles = [
		["camera", local.camera.enabled],
		["microphone", local.microphone.enabled],
		["screen", local.screen.enabled],
	] as const;
	for (const [id, enabled] of toggles) {
		const button = element<HTMLButtonElement>(id);
		signals.event(button, "click", () => enabled.set(!enabled.peek()));
		signals.run((effect) => {
			button.setAttribute("aria-pressed", String(effect.get(enabled)));
		});
	}

	return () => signals.close();
}

function main(): void {
	let link: Link;
	try {
		link = read(STORED);
	} catch (err) {
		fail(err);
		return;
	}

	element("name").textContent = link.name;
	element("ready").hidden = false;

	// Capture starts on a click, which some phones require before they open the camera.
	let leave: (() => void) | undefined;
	element("join").addEventListener("click", () => {
		element("ready").hidden = true;
		element("error").hidden = true;
		element("joined").hidden = false;
		// Leaving forgot the link, so a reload after joining again needs it back.
		remember(STORED, link);
		leave = join(link);
	});
	element("leave").addEventListener("click", () => {
		leave?.();
		leave = undefined;
		forget(STORED);
		element("joined").hidden = true;
		element("ready").hidden = false;
	});
}

main();
