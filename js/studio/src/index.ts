import { guestRedirect } from "./routing.ts";

const guest = guestRedirect(new URL(location.href));
if (guest) location.replace(guest);
