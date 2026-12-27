import { parse } from "./join/link.ts";

/** Only the old guest host issued invites at the producer root. */
export function guestRedirect(url: URL): URL | undefined {
	if (url.hostname !== "join.studio.moq.dev" || url.pathname !== "/" || !url.hash) return;
	try {
		parse(url.hash.slice(1));
	} catch {
		// Producer links (#mixer=...&token=...) and incomplete invites stay here.
		return;
	}
	// Keep the original fragment, including its encoding and any extra fields.
	const guest = new URL(url);
	guest.pathname = "/join/";
	return guest;
}
