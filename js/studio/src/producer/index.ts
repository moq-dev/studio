/**
 * The producer page: a browser studio for the headless mixer.
 *
 * @module
 */

import { Effect, Signal } from "@moq/signals";
import { Mixer, type Target } from "../api.ts";
import { session } from "../storage.ts";
import { addMenu } from "./add.ts";
import { h, keyed } from "./dom.ts";
import { guests } from "./guests.ts";
import { inspector } from "./inspector.ts";
import { shortcuts } from "./keys.ts";
import { layers } from "./layers.ts";
import { scenes } from "./scenes.ts";
import { stage } from "./stage.ts";
import { presence } from "./state.ts";
import { Studio } from "./studio.ts";
import { entered, forget, type Hint, remember, resolve, stripped } from "./target.ts";
import { topbar } from "./topbar.ts";

function open(root: HTMLElement, signal: AbortSignal, target: Target): void {
	const effect = new Effect();
	signal.addEventListener("abort", () => effect.close(), { signal: effect.abort });
	const mixer = new Mixer(target);
	effect.cleanup(() => mixer.close());
	const studio = new Studio(mixer);
	remember(session, target);

	const leave = (hint: Hint, problem?: string) => {
		if (signal.aborted) return;
		effect.close();
		forget(session);
		connect(root, signal, hint, problem);
	};
	effect.run((effect) => {
		if (effect.get(mixer.status) !== "unauthorized") return;
		// Closing the page from inside its own effect would wait on itself.
		queueMicrotask(() => leave({ url: target.url }, "The mixer refused that token."));
	});

	const add = addMenu(effect, studio);
	const banner = h("div", { class: "banner", role: "status" });
	effect.run((effect) => {
		const status = effect.get(mixer.status);
		banner.hidden = status === "connected";
		const reason = effect.get(mixer.error)?.message;
		banner.textContent =
			status === "disconnected"
				? `Lost the mixer${reason ? ` (${reason})` : ""}. The show goes on without this page. Reconnecting…`
				: "Connecting to the mixer…";
	});

	root.replaceChildren(
		topbar(effect, studio, () => leave({ url: target.url })),
		banner,
		layers(effect, studio, add.button),
		add.menu,
		stage(effect, studio),
		side(effect, studio),
		scenes(effect, studio),
		notices(effect, studio),
	);
	root.className = "studio";
	shortcuts(effect, studio);
}

/** The right column: the selected layer, or the guests. */
function side(effect: Effect, studio: Studio): HTMLElement {
	const tab = new Signal<"layer" | "guests">("guests");
	const panels = { layer: inspector(effect, studio), guests: guests(effect, studio) };
	const waiting = h("span", { class: "count" });
	const tabs = (
		[
			["layer", "Layer"],
			["guests", "Guests"],
		] as const
	).map(([id, label]) => {
		const button = h("button", { type: "button", role: "tab", onclick: () => tab.set(id) }, label);
		if (id === "guests") button.append(waiting);
		effect.run((effect) => {
			const on = effect.get(tab) === id;
			button.setAttribute("aria-selected", String(on));
			panels[id].hidden = !on;
		});
		return button;
	});
	effect.run((effect) => {
		const show = effect.get(studio.mixer.show);
		const count = show ? Object.keys(show.guests).filter((name) => presence(show, name) === "waiting").length : 0;
		waiting.textContent = String(count);
		waiting.title = `${count} in the greenroom`;
		waiting.hidden = count === 0;
	});
	// Selecting a layer is asking about it.
	effect.run((effect) => {
		if (effect.get(studio.selected) !== undefined) tab.set("layer");
	});
	return h(
		"section",
		{ class: "panel side", "aria-label": "Details" },
		h("header", { role: "tablist" }, ...tabs),
		h("div", { class: "scroll" }, panels.layer, panels.guests),
	);
}

function notices(effect: Effect, studio: Studio): HTMLElement {
	const root = h("div", { class: "notices", role: "log", "aria-live": "polite" });
	keyed(
		effect,
		root,
		(effect) => effect.get(studio.notices),
		(notice) => notice.id,
		(_, notice) => {
			const { id, text, tone } = notice.peek();
			return h("button", { type: "button", class: `notice ${tone}`, onclick: () => studio.dismiss(id) }, text);
		},
	);
	return root;
}

/** Ask which mixer to control. */
function connect(root: HTMLElement, signal: AbortSignal, hint: Hint, problem = ""): void {
	const url = h("input", {
		type: "url",
		required: true,
		value: hint.url?.href ?? "",
		placeholder: "https://mixer.example.com",
		spellcheck: "false",
	});
	const token = h("input", { type: "password", required: true, autocomplete: "off" });
	const error = h("p", { class: "error", role: "alert" }, problem);
	const form = h(
		"form",
		{ class: "connect" },
		h("h1", {}, "MoQ Studio"),
		h("p", { class: "hint" }, "Connect to a running mixer. It prints its address and token when it starts."),
		error,
		h("label", {}, "Mixer", url),
		h("label", {}, "Token", token),
		h("button", { type: "submit", class: "primary" }, "Connect"),
		h("p", { class: "hint" }, "Joining as a guest? Open the invitation from your host."),
	);
	form.addEventListener("submit", (event) => {
		event.preventDefault();
		if (signal.aborted) return;
		try {
			open(root, signal, entered(url.value, token.value));
		} catch (problem) {
			error.textContent = problem instanceof Error ? problem.message : String(problem);
		}
	});
	root.className = "lobby";
	root.replaceChildren(form);
	(hint.url ? token : url).focus();
}

/** Whether the mixer itself served this page. */
async function served(signal: AbortSignal): Promise<URL | undefined> {
	const base = new URL("./", location.href);
	try {
		const response = await fetch(new URL("api/v1/health", base), { signal });
		if (!response.ok) return;
		const health = (await response.json()) as { service?: string };
		return health.service === "moq-studio" ? base : undefined;
	} catch {
		// A page hosted elsewhere answers with whatever it likes.
		return undefined;
	}
}

async function load(root: HTMLElement, signal: AbortSignal): Promise<void> {
	let hint: Hint = {};
	let problem: string | undefined;
	try {
		hint = resolve(new URL(location.href), session);
	} catch (error) {
		problem = error instanceof Error ? error.message : String(error);
	}
	history.replaceState(null, "", stripped(new URL(location.href)));
	const { url, token } = hint;
	if (url && token) open(root, signal, { url, token });
	else {
		const address = url ?? (await served(signal));
		if (!signal.aborted) connect(root, signal, { url: address }, problem);
	}
}

export function main(root: HTMLElement): Promise<void> {
	let page = new AbortController();
	window.addEventListener("hashchange", () => {
		const fragment = new URLSearchParams(location.hash.slice(1));
		if (!fragment.has("token") && !fragment.has("mixer")) return;
		page.abort();
		page = new AbortController();
		void load(root, page.signal);
	});
	return load(root, page.signal);
}
