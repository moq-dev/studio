/**
 * Joining the show from this tab: the host gets an invitation of their own and
 * publishes their camera, microphone, and screen as any guest does.
 *
 * @module
 */

import { type Effect, Signal } from "@moq/signals";
import { feedError } from "../join/feed.ts";
import { guestName, parse } from "../join/link.ts";
import type { Session } from "../join/session.ts";
import { local as storage } from "../storage.ts";
import { h, type Icon, icon } from "./dom.ts";
import { inRoom } from "./state.ts";
import type { Studio } from "./studio.ts";

/** The name this browser last joined under. */
const NAME = "moq-studio-host";

export function host(effect: Effect, studio: Studio): HTMLElement {
	const { mixer, monitor } = studio;
	// Capture and encoding are most of the code, so only a tab that joins loads them.
	const load = () => Promise.all([import("../join/session.ts"), import("@moq/publish")]);
	type Modules = Awaited<ReturnType<typeof load>>;
	const session = new Signal<{ joined: Session; modules: Modules } | undefined>(undefined);
	effect.cleanup(() => session.peek()?.joined.close());
	const joining = new Signal(false);
	const muted = new Signal(true);
	effect.run((effect) => muted.set(!effect.get(monitor)));

	const name = h("input", { type: "text", value: storage.getItem(NAME) ?? "Host", "aria-label": "Your name" });
	const join = h("button", { type: "submit", class: "primary" }, "Join as host");
	const lobby = h("form", { class: "invite" }, name, join);
	lobby.addEventListener("submit", (event) => {
		event.preventDefault();
		if (joining.peek()) return;
		let wanted: string;
		try {
			wanted = guestName(name.value);
		} catch (problem) {
			studio.notify(problem instanceof Error ? problem.message : String(problem));
			return;
		}
		// Joining under someone else's name would take their place in the room.
		if (inRoom(mixer.show.peek(), wanted)) {
			studio.notify(`“${wanted}” is already in the room. Pick another name.`);
			return;
		}
		joining.set(true);
		storage.setItem(NAME, wanted);
		const start = async () => {
			const modules = await load();
			const { link } = await mixer.invite(wanted);
			if (effect.abort.aborted) return;
			const joined = new modules[0].Session(parse(new URL(link).hash.slice(1)), {
				preferences: { cameraEnabled: true, microphoneEnabled: true },
				muted,
			});
			session.set({ joined, modules });
			studio.hosting.set(true);
		};
		studio.act(
			"join the show",
			start().finally(() => joining.set(false)),
			"Guests need a mixer started with --relay and --room.",
		);
	});
	effect.run((effect) => {
		join.disabled = effect.get(joining);
	});

	const live = h("div", { class: "hosting" });
	effect.run((effect) => {
		const current = effect.get(session);
		lobby.hidden = current !== undefined;
		live.hidden = current === undefined;
		if (!current) return;
		const {
			joined,
			modules: [{ captureErrors }, Publish],
		} = current;
		const { local, connection } = joined;
		const picture = h("canvas", { class: "thumb" });
		const preview = new Publish.Preview.Renderer({
			canvas: picture,
			frames: local.camera.capture.out.frames,
			display: local.camera.capture.out.display,
			flip: true,
		});
		effect.cleanup(() => preview.close());

		const toggles = (
			[
				["camera", "Camera", local.camera.enabled],
				["mic", "Mic", local.microphone.enabled],
				["screen", "Screen", local.screen.enabled],
			] as const satisfies readonly (readonly [Icon, string, Signal<boolean>])[]
		).map(([symbol, label, enabled]) => {
			const button = h("button", { type: "button" }, icon(symbol), label);
			button.addEventListener("click", () => enabled.set(!enabled.peek()));
			effect.run((effect) => button.setAttribute("aria-pressed", String(effect.get(enabled))));
			return button;
		});
		const leave = h("button", { type: "button", class: "ghost danger" }, "Leave");
		leave.addEventListener("click", () => {
			joined.close();
			studio.hosting.set(false);
			session.set(undefined);
		});
		const status = h("p", { class: "hint" });
		effect.run((effect) => {
			const failure = effect.get(connection.error) ?? effect.get(joined.renewalError);
			const problems = captureErrors(effect, local);
			const feed = feedError(effect, joined.show);
			if (failure) problems.unshift(`Not connected: ${failure.message}.`);
			else if (feed) problems.unshift(feed);
			status.classList.toggle("error", problems.length > 0);
			status.textContent =
				problems.join(" ") ||
				(effect.get(connection.status) === "connected"
					? "You are in the room. Add your camera to a scene to go on air."
					: "Connecting…");
		});
		live.replaceChildren(picture, h("div", { class: "buttons" }, ...toggles, leave), status);
		effect.cleanup(() => live.replaceChildren());
	});
	return h("section", { class: "group" }, h("h3", {}, "You"), lobby, live);
}
