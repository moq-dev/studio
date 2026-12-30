/**
 * The stage: the program or the scene open off air, with handles over it to
 * move, resize, and crop layers directly.
 *
 * @module
 */

import { type Effect, type Getter, Signal } from "@moq/signals";
import { gesture, type ItemPatch } from "../api.ts";
import { h, icon, iconButton, s, setIcon } from "./dom.ts";
import { type Guides, HANDLES, type Handle, resize, round, snap, trim } from "./geometry.ts";
import { watch } from "./player.ts";
import { Preview, pageVisible, paint } from "./preview.ts";
import { editing, find, type Item, type Place, type Show } from "./state.ts";
import type { Studio } from "./studio.ts";

/** How close, in screen pixels, an edge sticks to a line. */
const REACH = 7;
/** How large a handle is, in screen pixels. */
const GRIP = 9;

interface Box {
	item: Item;
	place: Place;
}

/** The layers the stage shows, back to front, with the ones over every scene last. */
function boxes(show: Show | undefined): Box[] {
	if (!show) return [];
	const scene = editing(show);
	return [
		...(scene?.items ?? []).map((item) => ({ item, place: scene?.id as Place })),
		...show.collection.top.map((item) => ({ item, place: "top" as const })),
	];
}

/** Enter what is being typed, which would be lost if its field went first. */
function leaveField(): void {
	if (document.activeElement instanceof HTMLElement) document.activeElement.blur();
}

export function stage(effect: Effect, studio: Studio): HTMLElement {
	const { mixer, selected, cropping, monitor } = studio;
	const program = h("canvas", { class: "picture" });
	const still = h("canvas", { class: "picture" });
	const overlay = s("svg", { class: "overlay", preserveAspectRatio: "none" });
	const blank = h("div", { class: "stage-empty" });
	const frame = h("div", { class: "frame" }, program, still, blank, overlay);
	const fitBox = h("div", { class: "stage-fit" }, frame);

	// The host hears the return feed instead, which leaves out their own voice.
	const muted = new Signal(true);
	effect.run((effect) => muted.set(!effect.get(monitor) || effect.get(studio.hosting)));
	const preview = new Preview({
		mixer,
		play: watch(program, muted, mixer.target.url),
		paint: (jpeg) => paint(still, jpeg),
		visible: pageVisible(effect),
	});
	effect.cleanup(() => preview.close());
	effect.run((effect) => {
		still.hidden = effect.get(preview.mode) === "moq";
	});

	const canvas = effect.computed((effect) => effect.get(mixer.show)?.collection.canvas);
	/** Canvas pixels per screen pixel. */
	const scale = new Signal(1);
	const layout = () => {
		const size = canvas.peek();
		if (!size) return;
		const { clientWidth, clientHeight } = fitBox;
		const shown = Math.min(clientWidth / size.width, clientHeight / size.height);
		if (shown <= 0) return;
		frame.style.width = `${Math.floor(size.width * shown)}px`;
		frame.style.height = `${Math.floor(size.height * shown)}px`;
		scale.set(1 / shown);
	};
	const observer = new ResizeObserver(layout);
	observer.observe(fitBox);
	effect.cleanup(() => observer.disconnect());
	effect.run((effect) => {
		const size = effect.get(canvas);
		if (!size) return;
		overlay.setAttribute("viewBox", `0 0 ${size.width} ${size.height}`);
		layout();
	});

	// The rectangle being dragged is drawn from the pointer, never from the round trip.
	const guides = new Signal<Guides>({});
	const targets = s("g");
	const chrome = s("g");
	overlay.append(targets, chrome);

	const begin = (event: PointerEvent, box: Box, handle?: Handle) => {
		if (event.button !== 0) return;
		event.preventDefault();
		event.stopPropagation();
		if (!event.isPrimary) return;
		leaveField();
		// Leaving the field may have just changed this layer.
		const show = mixer.show.peek();
		const grabbed = show && find(show, box.item.id);
		if (!grabbed) return;
		selected.set(box.item.id);
		const { rect, crop } = grabbed.item;
		const id = gesture();
		const from = { x: event.clientX, y: event.clientY };
		const others = boxes(mixer.show.peek())
			.filter(({ item }) => item.id !== box.item.id && item.visible)
			.map(({ item }) => item.rect);
		const size = canvas.peek();
		const { pointerId } = event;
		const trimming = cropping.peek() || event.altKey;
		const patch = (what: string, change: ItemPatch) => studio.patchLayer(what, box.item.id, change, id);
		let moved = false;
		overlay.setPointerCapture(pointerId);
		const move = (event: PointerEvent) => {
			if (event.pointerId !== pointerId) return;
			const ratio = scale.peek();
			const dx = (event.clientX - from.x) * ratio;
			const dy = (event.clientY - from.y) * ratio;
			// A click that trembles is still a click.
			if (!moved && Math.hypot(dx, dy) < 3 * ratio) return;
			moved = true;
			if (handle && trimming) {
				const trimmed = trim(rect, crop, handle, dx, dy);
				patch("crop the layer", { rect: round(trimmed.rect), crop: trimmed.crop });
			} else if (handle) {
				const next = resize(rect, handle, dx, dy, !event.shiftKey);
				patch("resize the layer", { rect: round(next) });
			} else {
				let next = { ...rect, x: rect.x + dx, y: rect.y + dy };
				if (size && !event.ctrlKey && !event.metaKey) {
					const snapped = snap(next, size, others, REACH * ratio);
					next = snapped.rect;
					guides.set(snapped.guides);
				} else guides.set({});
				patch("move the layer", { rect: round(next) });
			}
		};
		const end = (event: PointerEvent) => {
			if (event.pointerId !== pointerId) return;
			overlay.removeEventListener("pointermove", move);
			overlay.removeEventListener("pointerup", end);
			overlay.removeEventListener("pointercancel", end);
			guides.set({});
		};
		overlay.addEventListener("pointermove", move);
		overlay.addEventListener("pointerup", end);
		overlay.addEventListener("pointercancel", end);
	};
	overlay.addEventListener("pointerdown", (event) => {
		if (!event.isPrimary) return;
		leaveField();
		selected.set(undefined);
	});

	effect.run((effect) => {
		targets.replaceChildren(
			...boxes(effect.get(mixer.show))
				// A locked layer lets the pointer through, so a backdrop never gets in the way.
				.filter(({ item }) => item.visible && !item.locked)
				.map((box) =>
					s("rect", {
						class: "target",
						...box.item.rect,
						onpointerdown: (event: PointerEvent) => begin(event, box),
					}),
				),
		);
	});

	effect.run((effect) => {
		const show = effect.get(mixer.show);
		const found = show && find(show, effect.get(selected));
		const ratio = effect.get(scale);
		const trimming = effect.get(cropping);
		const { x: lineX, y: lineY } = effect.get(guides);
		const size = effect.get(canvas);
		chrome.replaceChildren();
		if (size && lineX !== undefined) {
			chrome.append(s("line", { class: "guide", x1: lineX, x2: lineX, y1: 0, y2: size.height }));
		}
		if (size && lineY !== undefined) {
			chrome.append(s("line", { class: "guide", y1: lineY, y2: lineY, x1: 0, x2: size.width }));
		}
		if (!found) return;
		const { item, place } = found;
		const { rect } = item;
		const kind = `${place === "top" ? "top" : ""} ${trimming ? "cropping" : ""} ${item.visible ? "" : "hidden"}`;
		chrome.append(s("rect", { class: `outline ${kind}`, ...rect }));
		if (item.locked) return;
		const grip = GRIP * ratio;
		for (const handle of HANDLES) {
			const x = handle.includes("w")
				? rect.x
				: handle.includes("e")
					? rect.x + rect.width
					: rect.x + rect.width / 2;
			const y = handle.includes("n")
				? rect.y
				: handle.includes("s")
					? rect.y + rect.height
					: rect.y + rect.height / 2;
			const start = (event: PointerEvent) => begin(event, { item, place }, handle);
			// A finger needs more to hit than an eye needs to see.
			const reach = grip * 2;
			chrome.append(
				s("rect", {
					class: `handle ${kind}`,
					x: x - grip / 2,
					y: y - grip / 2,
					width: grip,
					height: grip,
					rx: grip / 5,
				}),
				s("rect", {
					class: `grab ${handle}`,
					x: x - reach / 2,
					y: y - reach / 2,
					width: reach,
					height: reach,
					onpointerdown: start,
				}),
			);
		}
	});

	const root = h("section", { class: "stage", "aria-label": "Stage" }, fitBox, bar(effect, studio, preview.mode));
	effect.run((effect) => {
		const show = effect.get(mixer.show);
		const offAir = show?.off_air_scene != null;
		root.dataset.tally = offAir ? "off-air" : show?.program_scene == null ? "blank" : "program";
		const message = !show
			? "Waiting for the mixer"
			: !offAir && show.program_scene === null
				? "Program is blank. Take a scene to bring the show back."
				: effect.get(preview.error)
					? "No picture from the mixer"
					: "";
		blank.textContent = message;
		blank.hidden = message === "";
	});
	return root;
}

/** Under the picture: what it is, and how to put it on air. */
function bar(effect: Effect, studio: Studio, mode: Getter<"moq" | "frame">): HTMLElement {
	const { mixer, cropping, monitor, hosting } = studio;
	const tally = h("span", { class: "tally" });
	const name = h("strong", { class: "scene-name" });
	const hint = h("span", { class: "hint" });
	const source = h("span", { class: "chip quiet" });

	const crop = iconButton("crop", "Crop with the handles", () => cropping.set(!cropping.peek()));
	effect.run((effect) => crop.setAttribute("aria-pressed", String(effect.get(cropping))));

	const listen = iconButton("soundOff", "Listen to the program", () => monitor.set(!monitor.peek()));
	effect.run((effect) => {
		const on = effect.get(monitor);
		setIcon(listen, on ? "sound" : "soundOff", on ? "Stop listening to the program" : "Listen to the program");
		listen.setAttribute("aria-pressed", String(on));
		// JPEGs are silent, so without a private preview only a host's return feed has sound.
		listen.hidden = effect.get(mode) !== "moq" && !effect.get(hosting);
	});

	const onAir = (send: (id: number) => Promise<unknown>, what: string) => () => {
		const id = mixer.show.peek()?.off_air_scene;
		if (id != null) studio.act(what, send(id));
	};
	const back = h("button", { type: "button", class: "ghost" }, "Back to program");
	back.addEventListener("click", () => {
		const id = mixer.show.peek()?.program_scene;
		if (id != null) studio.act("return to the program", mixer.offAir(id));
	});
	const cut = h(
		"button",
		{ type: "button", onclick: onAir((id) => mixer.cut(id), "cut to the scene") },
		icon("cut"),
		"Cut",
	);
	const take = h(
		"button",
		{ type: "button", class: "take", onclick: onAir((id) => mixer.take(id), "take the scene") },
		"Take",
	);

	effect.run((effect) => {
		const show = effect.get(mixer.show);
		const scene = show && editing(show);
		const offAir = show?.off_air_scene != null;
		tally.textContent = offAir ? "Off air" : "Program";
		name.textContent = scene?.name ?? "Blank";
		hint.textContent = offAir ? "Viewers cannot see these edits" : scene ? "Edits show to viewers at once" : "";
		cut.hidden = take.hidden = !offAir;
		back.hidden = !offAir || show?.program_scene == null;
	});
	effect.run((effect) => {
		const moq = effect.get(mode) === "moq";
		source.textContent = moq ? "MoQ" : "JPEG";
		source.title = moq
			? "Playing the private preview over MoQ"
			: "Showing still frames from the mixer, without sound";
	});
	return h(
		"div",
		{ class: "stage-bar" },
		tally,
		name,
		hint,
		h("span", { class: "spacer" }),
		source,
		listen,
		crop,
		back,
		cut,
		take,
	);
}
