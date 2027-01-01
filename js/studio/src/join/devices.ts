/**
 * Opening the camera and microphone a guest picked, or the defaults once a
 * picked one is gone.
 *
 * @module
 */

/**
 * Open what `wanted` asks for. A picked device that was unplugged since fails
 * as overconstrained, so `refresh` drops it from what `wanted` asks for next.
 */
export async function open(
	media: Pick<MediaDevices, "getUserMedia">,
	wanted: () => MediaStreamConstraints,
	refresh: () => Promise<void>,
): Promise<MediaStream> {
	try {
		return await media.getUserMedia(wanted());
	} catch (error) {
		if ((error as { name?: string } | undefined)?.name !== "OverconstrainedError") throw error;
		await refresh();
		return media.getUserMedia(wanted());
	}
}
