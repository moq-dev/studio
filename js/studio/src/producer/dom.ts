/**
 * The few DOM helpers the page needs: elements, icons, keyed lists, and popovers.
 *
 * @module
 */

import { Effect, type Getter, Signal } from "@moq/signals";

export type Child = Node | string | false | undefined | null;

/** Attributes, `on*` listeners, and `class`. `true` and `false` set or omit an attribute. */
export type Props = { class?: string } & Record<string, unknown>;

function apply(element: Element, props: Props, children: Child[]): void {
	for (const [name, value] of Object.entries(props)) {
		if (value === undefined || value === false || value === null) continue;
		if (typeof value === "function") {
			element.addEventListener(name.slice(2), value as EventListener);
		} else element.setAttribute(name, value === true ? "" : String(value));
	}
	for (const child of children) if (child) element.append(child);
}

/** Create an HTML element. */
export function h<K extends keyof HTMLElementTagNameMap>(
	tag: K,
	props: Props = {},
	...children: Child[]
): HTMLElementTagNameMap[K] {
	const element = document.createElement(tag);
	apply(element, props, children);
	return element;
}

/** Create an SVG element. */
export function s<K extends keyof SVGElementTagNameMap>(
	tag: K,
	props: Props = {},
	...children: Child[]
): SVGElementTagNameMap[K] {
	const element = document.createElementNS("http://www.w3.org/2000/svg", tag);
	apply(element, props, children);
	return element;
}

/** Paths on a 24 unit grid, drawn with a round 1.75 stroke. */
const ICONS = {
	add: "M12 5v14M5 12h14",
	alert: "M12 8v5M12 16.5v.01M10.3 4 2.6 17.5A2 2 0 0 0 4.3 20.5h15.4a2 2 0 0 0 1.7-3L13.7 4a2 2 0 0 0-3.4 0Z",
	broadcast:
		"M12 12v.01M8.5 15.5a5 5 0 0 1 0-7M15.5 8.5a5 5 0 0 1 0 7M5.6 18.4a9 9 0 0 1 0-12.8M18.4 5.6a9 9 0 0 1 0 12.8",
	camera: "M3 7.5A1.5 1.5 0 0 1 4.5 6h9A1.5 1.5 0 0 1 15 7.5v9a1.5 1.5 0 0 1-1.5 1.5h-9A1.5 1.5 0 0 1 3 16.5ZM15 10.5l6-3.5v10l-6-3.5",
	check: "m5 12.5 4.5 4.5L19 7.5",
	close: "m6 6 12 12M18 6 6 18",
	color: "M12 3.5s6.5 6.3 6.5 10.5a6.5 6.5 0 0 1-13 0C5.5 9.8 12 3.5 12 3.5Z",
	copy: "M9 9h11v11H9zM5 15H4V4h11v1",
	crop: "M7 2v15h15M2 7h15v15",
	cut: "M13 3v18M4 8l4 4-4 4M20 8l-4 4 4 4",
	down: "m6 9 6 6 6-6",
	edit: "M4 20h4L19.5 8.5a2.1 2.1 0 0 0-3-3L5 17ZM14.5 7.5l3 3",
	eye: "M2.5 12S6 5.5 12 5.5 21.5 12 21.5 12 18 18.5 12 18.5 2.5 12 2.5 12ZM12 9.2a2.8 2.8 0 1 1 0 5.6 2.8 2.8 0 0 1 0-5.6Z",
	eyeOff: "m4 4 16 16M9.5 5.9A9 9 0 0 1 12 5.5c6 0 9.5 6.5 9.5 6.5a17 17 0 0 1-2.7 3.4M6.3 7.7A16.5 16.5 0 0 0 2.5 12S6 18.5 12 18.5a9 9 0 0 0 4-1",
	fit: "M4 9V4h5M20 9V4h-5M4 15v5h5M20 15v5h-5",
	guests: "M9 11a3.5 3.5 0 1 0 0-7 3.5 3.5 0 0 0 0 7ZM2.5 20a6.5 6.5 0 0 1 13 0M16 4.3a3.5 3.5 0 0 1 0 6.4M18 14a6.5 6.5 0 0 1 3.5 6",
	health: "M3 12h4l2.5-7 5 14L17 12h4",
	image: "M4 5h16v14H4zM4 16l5-5 4 4 2.5-2.5L20 17M15.5 9v.01",
	lock: "M6 11h12v9H6zM8.5 11V7.5a3.5 3.5 0 0 1 7 0V11",
	unlock: "M6 11h12v9H6zM8.5 11V7.5A3.5 3.5 0 0 1 15 6",
	media: "M4 5h16v14H4zM10 9v6l5-3Z",
	mic: "M12 3.5a3 3 0 0 1 3 3v5a3 3 0 0 1-6 0v-5a3 3 0 0 1 3-3ZM5.5 11.5a6.5 6.5 0 0 0 13 0M12 18v3",
	more: "M5 12v.01M12 12v.01M19 12v.01",
	output: "M12 15V4M7.5 8.5 12 4l4.5 4.5M4 15v5h16v-5",
	play: "M7 4.5v15l12-7.5Z",
	redo: "M20 5v5h-5M20 10a8 8 0 1 0-1.5 7",
	scene: "M4 5h16v14H4zM4 14h16M12 14v5",
	screen: "M3 4.5h18v12H3zM8 20.5h8M12 16.5v4",
	settings: "M4 7h9M17 7h3M4 17h3M11 17h9M15 5v4M9 15v4",
	sound: "M4 9.5v5h3.5L12 18.5v-13L7.5 9.5ZM15.5 9a4.2 4.2 0 0 1 0 6M18 6.5a8 8 0 0 1 0 11",
	soundOff: "M4 9.5v5h3.5L12 18.5v-13L7.5 9.5ZM16 9.5l5 5M21 9.5l-5 5",
	stop: "M6 6h12v12H6z",
	text: "M5 7V5h14v2M12 5v14M9 19h6",
	trash: "M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13M10 11v5M14 11v5",
	undo: "M4 5v5h5M4 10a8 8 0 1 1 1.5 7",
	up: "m6 15 6-6 6 6",
} as const;

export type Icon = keyof typeof ICONS;

export function icon(name: Icon): SVGSVGElement {
	return s("svg", { class: "icon", viewBox: "0 0 24 24", "aria-hidden": "true" }, s("path", { d: ICONS[name] }));
}

/** A button showing only an icon, named for screen readers and by its tooltip. */
export function iconButton(name: Icon, label: string, onclick: (event: MouseEvent) => void, props: Props = {}) {
	const { class: extra, ...rest } = props;
	return h(
		"button",
		{ type: "button", class: `icon-button ${extra ?? ""}`, title: label, "aria-label": label, onclick, ...rest },
		icon(name),
	);
}

/** Swap the icon and name of an {@link iconButton}. */
export function setIcon(button: HTMLButtonElement, name: Icon, label: string): void {
	if (button.title === label) return;
	button.replaceChildren(icon(name));
	button.title = label;
	button.setAttribute("aria-label", label);
}

/**
 * Keep `parent`'s children in step with `items`. A row lives for as long as its
 * key does and follows its item through a signal, so a change elsewhere never
 * interrupts typing or a drag.
 */
export function keyed<T>(
	effect: Effect,
	parent: Element,
	items: (effect: Effect) => readonly T[],
	key: (item: T) => string | number,
	create: (effect: Effect, item: Getter<T>) => Element,
): void {
	const rows = new Map<string | number, { effect: Effect; item: Signal<T>; element: Element }>();
	effect.cleanup(() => {
		for (const row of rows.values()) {
			row.effect.close();
			row.element.remove();
		}
		rows.clear();
	});
	effect.run((effect) => {
		const wanted = new Map(items(effect).map((item) => [key(item), item]));
		for (const [name, row] of rows) {
			if (wanted.has(name)) continue;
			row.effect.close();
			row.element.remove();
			rows.delete(name);
		}
		let previous: Element | null = null;
		for (const [name, value] of wanted) {
			let row = rows.get(name);
			if (row) row.item.set(value);
			else {
				const scope = new Effect();
				const item = new Signal(value);
				row = { effect: scope, item, element: create(scope, item) };
				rows.set(name, row);
			}
			const after: Element | null = previous ? previous.nextElementSibling : parent.firstElementChild;
			// Moving an element drops its focus, so leave one already in place alone.
			if (after !== row.element) parent.insertBefore(row.element, after);
			previous = row.element;
		}
	});
}

/** Open `content` under `button` when it is clicked, until a click or Escape elsewhere. */
export function popover(button: HTMLButtonElement, content: HTMLElement): void {
	content.setAttribute("popover", "auto");
	content.classList.add("popover");
	button.setAttribute("aria-haspopup", "dialog");
	button.popoverTargetElement = content;
	const align = () => {
		const anchor = button.getBoundingClientRect();
		const { offsetWidth: width, offsetHeight: height } = content;
		const margin = 8;
		const left = Math.min(anchor.left, innerWidth - width - margin);
		const below = anchor.bottom + 6;
		const top = below + height + margin > innerHeight ? Math.max(margin, anchor.top - height - 6) : below;
		content.style.left = `${Math.max(margin, left)}px`;
		content.style.top = `${top}px`;
	};
	const watch = new ResizeObserver(align);
	content.addEventListener("toggle", (event) => {
		const open = (event as ToggleEvent).newState === "open";
		button.setAttribute("aria-expanded", String(open));
		if (open) {
			align();
			watch.observe(content);
			content.querySelector<HTMLElement>("[autofocus]")?.focus();
		} else watch.disconnect();
	});
}
