import { guestRedirect } from "./routing.ts";

const guest = guestRedirect(new URL(location.href));
if (guest) location.replace(guest);
else {
	const root = document.getElementById("app");
	if (!root) throw new Error("missing #app");
	// Loaded only here, so a redirected guest never waits for it.
	void import("./producer/index.ts").then(({ main }) => main(root));
}
