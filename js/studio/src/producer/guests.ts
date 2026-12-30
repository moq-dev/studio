/**
 * The guests: who is invited, who is waiting, and who is on air, with a live
 * picture of each before anyone else sees them.
 *
 * @module
 */

import { type Effect, type Getter, Signal } from "@moq/signals";
import { renderSVG } from "uqr";
import type { Invite } from "../api.ts";
import { h, icon, iconButton, keyed } from "./dom.ts";
import { host } from "./host.ts";
import { strip } from "./layers.ts";
import { thumbnail } from "./preview.ts";
import { type Guest, guestSources, type Presence, presence } from "./state.ts";
import type { Studio } from "./studio.ts";

/** A guest's tile moves twice a second, enough to check framing and light. */
const TILE_PERIOD = 500;

const PRESENCE: Record<Presence, string> = {
	air: "On air",
	waiting: "Greenroom",
	invited: "Invited",
	removed: "Removed",
};

const ROOM_HINT = "Guests need a mixer started with --relay and --room.";

interface Row {
	name: string;
	guest: Guest;
}

export function guests(effect: Effect, studio: Studio): HTMLElement {
	const { mixer } = studio;
	const invites = new Signal<readonly Invite[]>([]);

	const name = h("input", { type: "text", placeholder: "Guest name", "aria-label": "Guest name", required: true });
	const form = h("form", { class: "invite" }, name, h("button", { type: "submit", class: "primary" }, "Invite"));
	const invite = async (who: string) => {
		const made = await mixer.invite(who);
		invites.update((invites) => [made, ...invites.filter((other) => other.name !== made.name)]);
	};
	form.addEventListener("submit", (event) => {
		event.preventDefault();
		const who = name.value.trim();
		if (!who) return;
		const hasControl = [...who].some((character) => {
			const code = character.codePointAt(0) ?? 0;
			return code <= 0x1f || (code >= 0x7f && code <= 0x9f);
		});
		if (/[\\/?#*]/.test(who) || hasControl || who.startsWith(".")) {
			studio.notify("A guest’s name cannot contain /, \\, ?, #, *, or control characters, or start with a dot.");
			return;
		}
		name.value = "";
		studio.act(`invite ${who}`, invite(who), ROOM_HINT);
	});

	const cards = h("div", { class: "invites" });
	keyed(
		effect,
		cards,
		(effect) => effect.get(invites),
		(invite) => invite.link,
		(_, made) =>
			ticket(studio, made.peek(), () => invites.update((all) => all.filter((one) => one !== made.peek()))),
	);
	let present = new Set<string>();
	effect.run((effect) => {
		const guests = Object.entries(effect.get(mixer.show)?.guests ?? {});
		const now = new Set(guests.filter(([, guest]) => guest.camera).map(([name]) => name));
		// A guest who just came in has no more use for the card. One already here may want it for another device.
		const arrived = (name: string) => now.has(name) && !present.has(name);
		if (invites.peek().some((invite) => arrived(invite.name))) {
			invites.update((all) => all.filter((invite) => !arrived(invite.name)));
		}
		present = now;
	});

	const list = h("div", { class: "guest-list" });
	const order: Presence[] = ["waiting", "air", "invited", "removed"];
	const rows = (effect: Effect): Row[] => {
		const show = effect.get(mixer.show);
		if (!show) return [];
		return Object.entries(show.guests)
			.map(([name, guest]) => ({ name, guest }))
			.sort(
				(a, b) =>
					order.indexOf(presence(show, a.name)) - order.indexOf(presence(show, b.name)) ||
					a.name.localeCompare(b.name),
			);
	};
	keyed(
		effect,
		list,
		rows,
		(row) => row.name,
		(effect, row) => tile(effect, studio, row, (name) => studio.act(`invite ${name}`, invite(name), ROOM_HINT)),
	);
	const empty = h("p", { class: "empty" }, "Nobody is invited yet. Name a guest to get their private link.");
	effect.run((effect) => {
		empty.hidden = rows(effect).length > 0;
	});
	return h(
		"div",
		{ class: "guests" },
		host(effect, studio),
		h("section", { class: "group" }, h("h3", {}, "Guests"), form, cards, list, empty),
	);
}

/** A fresh invitation, to scan or send. */
function ticket(studio: Studio, invite: Invite, dismiss: () => void): HTMLElement {
	const code = h("div", { class: "qr", role: "img", "aria-label": `QR code inviting ${invite.name}` });
	code.innerHTML = renderSVG(invite.link, { ecc: "L", border: 2 });
	const copy = h("button", { type: "button", class: "primary" }, icon("copy"), "Copy link");
	copy.addEventListener("click", () => {
		studio.act(
			"copy the link",
			navigator.clipboard
				.writeText(invite.link)
				.then(() => studio.notify(`Copied ${invite.name}’s link`, "good")),
		);
	});
	const expires = new Date(invite.expires * 1000).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
	return h(
		"div",
		{ class: "ticket" },
		h(
			"div",
			{ class: "ticket-text" },
			h("strong", {}, invite.name),
			h("p", { class: "hint" }, `Private to them. Join before ${expires}.`),
		),
		code,
		copy,
		iconButton("close", "Dismiss", dismiss),
	);
}

function tile(effect: Effect, studio: Studio, row: Getter<Row>, invite: (name: string) => void): HTMLElement {
	const { mixer } = studio;
	const { name } = row.peek();
	const badge = h("span", { class: "badge" });
	const screens = h("div", { class: "tile-pictures" });
	const sound = h("div", { class: "layer-sound" });
	const actions = h("div", { class: "buttons" });
	const root = h(
		"article",
		{ class: "guest" },
		screens,
		h("header", {}, h("strong", { title: name }, name), badge),
		sound,
		actions,
	);

	const camera = effect.computed((effect) => {
		const show = effect.get(mixer.show);
		return show?.guests[name]?.camera ? guestSources(show, name).camera : undefined;
	});
	const screen = effect.computed((effect) => {
		const show = effect.get(mixer.show);
		return show?.guests[name]?.screen ? guestSources(show, name).screen : undefined;
	});
	for (const source of [camera, screen]) {
		effect.run((effect) => {
			const shown = effect.get(source);
			if (!shown) return;
			const picture = h("canvas", { class: "thumb" });
			screens.append(picture);
			effect.cleanup(() => picture.remove());
			thumbnail(effect, mixer, picture, { source: shown }, TILE_PERIOD);
		});
	}
	effect.run((effect) => {
		const shown = effect.get(camera);
		sound.hidden = !shown;
		if (!shown) return;
		sound.append(...strip(effect, studio, shown));
		effect.cleanup(() => sound.replaceChildren());
	});

	const button = (label: string, run: () => void, danger = false) =>
		h("button", { type: "button", class: danger ? "ghost danger" : "", onclick: run }, label);
	const place = (source: Getter<string | undefined>, label: string) => {
		const add = button(label, () => {
			const shown = source.peek();
			if (shown) studio.act(`add ${name} to the scene`, studio.placeSource(shown));
		});
		effect.run((effect) => {
			add.hidden = !effect.get(source);
		});
		return add;
	};
	const again = button("New link", () => invite(name));
	const revoke = button("Remove", () => studio.act(`remove ${name}`, mixer.revoke(name)), true);
	revoke.title = "Take them off every scene and stop renewing their link";
	actions.append(place(camera, "Add camera"), place(screen, "Add screen"), again, revoke);

	effect.run((effect) => {
		const show = effect.get(mixer.show);
		if (!show?.guests[name]) return;
		const { guest } = effect.get(row);
		const where = presence(show, name);
		root.dataset.presence = where;
		badge.textContent = guest.renewal === "failed" ? "Link not renewing" : PRESENCE[where];
		again.hidden = guest.camera && !guest.removed;
		revoke.hidden = guest.removed;
	});
	return root;
}
