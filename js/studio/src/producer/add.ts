/**
 * The Add menu: a guest in the room, a file, a title, or anything the show
 * already has, into the scene being edited or over every scene.
 *
 * @module
 */

import { type Effect, Signal } from "@moq/signals";
import { h, type Icon, icon, iconButton, keyed, popover } from "./dom.ts";
import { sourceIcon } from "./layers.ts";
import { basename, editing, guestSources, type Place, placed, type Source } from "./state.ts";
import type { Studio } from "./studio.ts";

interface Kind {
	id: Source["kind"];
	label: string;
	icon: Icon;
	/** What the one field asks for. */
	field: string;
	placeholder: string;
	/** The source and its name from what was entered. */
	make: (value: string) => { name: string; source: Source };
}

const KINDS: readonly Kind[] = [
	{
		id: "text",
		label: "Title",
		icon: "text",
		field: "Text",
		placeholder: "Ada Lovelace",
		make: (text) => ({
			name: text.split("\n")[0].slice(0, 32),
			source: { kind: "text", text, size: 56, background: "#000000b3", padding: 24, radius: 12 },
		}),
	},
	{
		id: "media",
		label: "Video or audio",
		icon: "media",
		field: "File on the mixer",
		placeholder: "intro.mp4",
		make: (path) => ({ name: basename(path), source: { kind: "media", path, restart: true } }),
	},
	{
		id: "image",
		label: "Image",
		icon: "image",
		field: "File on the mixer",
		placeholder: "logo.png",
		make: (path) => ({ name: basename(path), source: { kind: "image", path } }),
	},
	{
		id: "broadcast",
		label: "MoQ broadcast",
		icon: "broadcast",
		field: "Path on the relay",
		placeholder: "stage/camera.hang",
		make: (path) => ({ name: basename(path), source: { kind: "broadcast", path } }),
	},
	{
		id: "color",
		label: "Color",
		icon: "color",
		field: "Color",
		placeholder: "",
		make: (color) => ({ name: "Color", source: { kind: "color", color } }),
	},
	{
		id: "scene",
		label: "Scene",
		icon: "scene",
		field: "Scene to nest",
		placeholder: "",
		make: (scene) => ({ name: scene, source: { kind: "scene", scene } }),
	},
];

export function addMenu(effect: Effect, studio: Studio): { button: HTMLButtonElement; menu: HTMLElement } {
	const { mixer } = studio;
	const button = h("button", { type: "button", class: "primary small" }, icon("add"), "Add");
	const menu = h("div", { class: "add" });
	popover(button, menu);

	const onTop = new Signal(false);
	const where = (): Place | undefined => (onTop.peek() ? "top" : undefined);
	const run = (what: string, action: Promise<unknown>) => {
		menu.hidePopover();
		studio.act(what, action);
	};

	const kind = new Signal<Kind | undefined>(undefined);
	menu.addEventListener("toggle", (event) => {
		if ((event as ToggleEvent).newState === "closed") kind.set(undefined);
	});
	const kinds = h("div", { class: "kinds" });
	for (const option of KINDS) {
		const choice = h(
			"button",
			{ type: "button", onclick: () => kind.set(option) },
			icon(option.icon),
			option.label,
		);
		effect.run((effect) => choice.setAttribute("aria-pressed", String(effect.get(kind) === option)));
		kinds.append(choice);
	}

	const form = h("form", { class: "entry" });
	effect.run((effect) => {
		const chosen = effect.get(kind);
		form.hidden = !chosen;
		if (!chosen) return;
		const input =
			chosen.id === "color"
				? h("input", { type: "color", value: "#1b2a4a" })
				: chosen.id === "scene"
					? h("select")
					: h("input", { type: "text", placeholder: chosen.placeholder, required: true });
		if (chosen.id === "scene") {
			const show = mixer.show.peek();
			const inside = show && editing(show)?.name;
			// A scene cannot draw itself.
			const names = show?.collection.scenes.map((scene) => scene.name).filter((name) => name !== inside) ?? [];
			input.append(...names.map((name) => new Option(name, name)));
		}
		form.replaceChildren(
			h("label", { class: "field stacked" }, h("span", { class: "field-label" }, chosen.field), input),
			h("button", { type: "submit", class: "primary" }, "Add"),
		);
		form.onsubmit = (event) => {
			event.preventDefault();
			const value = input.value.trim();
			if (!value) return;
			const { name, source } = chosen.make(value);
			run(`add “${name}”`, studio.create(name, source, where()));
		};
		input.focus();
	});

	const guests = h("div", { class: "source-list" });
	const guestRows = (effect: Effect): string[] => {
		const show = effect.get(mixer.show);
		if (!show) return [];
		return Object.entries(show.guests).flatMap(([name, guest]) => {
			const { camera, screen } = guestSources(show, name);
			return [guest.camera && camera, guest.screen && screen].filter((source) => typeof source === "string");
		});
	};
	const existing = h("div", { class: "source-list" });
	const existingRows = (effect: Effect): string[] => {
		const taken = new Set(guestRows(effect));
		return Object.keys(effect.get(mixer.show)?.collection.sources ?? {}).filter((name) => !taken.has(name));
	};
	const entry = (effect: Effect, name: string) => {
		const source = mixer.show.peek()?.collection.sources[name];
		const forget = iconButton("trash", "Remove from the show", () =>
			studio.act(`remove “${name}”`, studio.forget(name)),
		);
		effect.run((effect) => {
			const show = effect.get(mixer.show);
			// One that a layer still shows would leave a hole in its scene.
			forget.hidden = !show || placed(show, name) || guestRows(effect).includes(name);
		});
		return h(
			"div",
			{ class: "source" },
			h(
				"button",
				{ type: "button", onclick: () => run(`add “${name}”`, studio.placeSource(name, where())) },
				icon(sourceIcon(source)),
				h("span", {}, name),
			),
			forget,
		);
	};
	keyed(
		effect,
		guests,
		guestRows,
		(name) => name,
		(effect, name) => entry(effect, name.peek()),
	);
	keyed(
		effect,
		existing,
		existingRows,
		(name) => name,
		(effect, name) => entry(effect, name.peek()),
	);

	const section = (title: string, list: HTMLElement, rows: (effect: Effect) => string[]) => {
		const root = h("section", {}, h("h3", {}, title), list);
		effect.run((effect) => {
			root.hidden = rows(effect).length === 0;
		});
		return root;
	};

	const top = h("input", { type: "checkbox", role: "switch", class: "switch" });
	top.addEventListener("change", () => onTop.set(top.checked));
	const note = h("p", { class: "hint" });
	effect.run((effect) => {
		const show = effect.get(mixer.show);
		const scene = show && editing(show);
		const live = show?.off_air_scene == null && scene?.id === show?.program_scene;
		note.textContent = effect.get(onTop)
			? "Shows over every scene, at once."
			: !scene
				? "No scene is open, so only always-on-top layers can be added."
				: live
					? `Shows to viewers at once: “${scene.name}” is on program.`
					: `Goes into “${scene.name}”, off air.`;
	});
	menu.append(
		h("label", { class: "field" }, h("span", { class: "field-label" }, "Always on top"), top),
		note,
		section("Guests here now", guests, guestRows),
		h("section", {}, h("h3", {}, "New"), kinds, form),
		section("In this show", existing, existingRows),
	);
	return { button, menu };
}
