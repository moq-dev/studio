/**
 * One participant's session in the studio's room: their camera, microphone, and
 * screen going out, their token being renewed, and the show coming back without
 * their own voice. A guest runs one on the join page, and a host in the
 * producer page.
 *
 * @module
 */

import * as Net from "@moq/net";
import type * as Publish from "@moq/publish";
import { Local } from "@moq/room";
import { Effect, type Getter, Signal } from "@moq/signals";
import * as Watch from "@moq/watch";
import * as Feed from "./feed.ts";
import type { Link } from "./link.ts";
import * as Renew from "./renew.ts";

/** What to capture from the start. */
export type Preferences = {
	cameraId?: string;
	microphoneId?: string;
	cameraEnabled: boolean;
	microphoneEnabled: boolean;
};

export type SessionOptions = {
	preferences: Preferences;
	/** Where to show the returned program, or its sound alone without one. */
	canvas?: HTMLCanvasElement;
	/** Silence the returned program. */
	muted?: Getter<boolean>;
	/** Called with `link` once it holds a newer token. */
	onRenew?: (link: Link) => void;
};

/** A participant in the room, until {@link Session.close}. */
export class Session {
	readonly connection: Net.Connection;
	/** What this participant publishes. */
	readonly local: Local;
	/** The program, with everyone's sound but their own, so they hear no echo of themselves. */
	readonly show: Watch.Player;
	#renewalError = new Signal<Error | undefined>(undefined);
	/** Why the newest token has not arrived. */
	readonly renewalError: Getter<Error | undefined> = this.#renewalError;
	#signals = new Effect();

	constructor(link: Link, options: SessionOptions) {
		const { preferences, canvas, muted, onRenew } = options;
		// The token rides SETUP rather than the URL, and each renewal replaces it in band.
		const tokens = new Signal<readonly string[]>([link.jwt]);
		this.connection = new Net.Connection({ url: link.url, versions: [Renew.VERSION], tokens, enabled: true });
		this.#signals.cleanup(() => this.connection.close());

		const renewal = Renew.follow(
			this.connection.origin,
			Renew.path(link.name, link.generation),
			(jwt) => {
				this.#renewalError.set(undefined);
				tokens.set([jwt]);
				// So joining again, or a reload, uses the newest token once the link's has expired.
				link.jwt = jwt;
				onRenew?.(link);
			},
			{
				onError: (error) => this.#renewalError.set(error instanceof Error ? error : new Error(String(error))),
				onClose: () => this.#renewalError.set(undefined),
			},
		);
		this.#signals.cleanup(() => renewal.close());

		this.show = new Watch.Player({
			origin: this.connection.origin,
			name: Feed.path(link.name, link.generation),
			// Claim the receive rate, so the player drops to the half size their link can carry.
			viewer: { viewers: this.connection.viewers },
			video: canvas ? { canvas } : undefined,
			audio: { muted },
		});
		this.#signals.cleanup(() => this.show.close());

		this.local = new Local({
			origin: this.connection.origin,
			bandwidth: this.connection.allocator,
			identity: Net.Path.from(link.name),
			enabled: true,
			camera: { enabled: false },
			microphone: { enabled: false },
			user: { id: link.name, name: link.name },
		});
		this.#signals.cleanup(() => this.local.close());
		this.local.camera.source.device.preferred.set(preferences.cameraId);
		this.local.microphone.source.device.preferred.set(preferences.microphoneId);
		this.local.camera.enabled.set(preferences.cameraEnabled);
		this.local.microphone.enabled.set(preferences.microphoneEnabled);
	}

	close(): void {
		this.#signals.close();
	}
}

/** Why a device ended, in words the person holding it can act on. */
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

/**
 * What keeps `local`'s devices from being sent. A refused permission or a
 * missing device leaves the toggle on with nothing sent, so say so.
 */
export function captureErrors(effect: Effect, local: Local): string[] {
	const failures = [
		["camera", effect.get(local.camera.source.out.state)],
		["microphone", effect.get(local.microphone.source.out.state)],
	] as const;
	const messages = failures.flatMap(([device, state]) =>
		state.kind === "ended" ? [`No ${device}: ${endMessage(state)}`] : [],
	);
	const cameraError = local.camera.error ? effect.get(local.camera.error) : undefined;
	const screenError = local.screen.error ? effect.get(local.screen.error) : undefined;
	if (cameraError) messages.push(`Camera encoder stopped: ${cameraError.message}`);
	if (screenError) messages.push(`Screen encoder stopped: ${screenError.message}`);
	const share = effect.get(local.screen.source.out.state);
	// The room turns sharing off as soon as the picker or the share ends.
	if (share.kind === "ended" && share.reason !== "stopped") {
		messages.push(
			share.reason === "dismissed"
				? "No screen shared: turn Share screen on to pick one."
				: `No screen shared: ${endMessage(share)}`,
		);
	}
	return messages;
}
