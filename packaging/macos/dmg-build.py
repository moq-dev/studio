# dmg.sh's driver for dmgbuild: builds the image from dmg.py's settings and, if
# a detach attempt fails, lists what holds the image's devices and volume.
# A held volume reads "couldn't unmount", a held device "couldn't eject"; the
# one CI failure was the latter, which nothing does on an idle Mac, so the
# listing is how a recurrence names its culprit.
import os.path
import subprocess
import sys

from dmgbuild import build_dmg

app, dmg = sys.argv[1], sys.argv[2]

# Device nodes and the mount point from hdiutil's attach.
held = []


def callback(event):
    if event.get("type") != "command::finished":
        return
    if event["command"] == "hdiutil::attach" and not event["ret"]:
        for entity in event["output"]["system-entities"]:
            dev = entity["dev-entry"]
            held.extend([dev, dev.replace("/dev/disk", "/dev/rdisk", 1)])
            if entity.get("mount-point"):
                held.append(entity["mount-point"])
    elif event["command"] == "hdiutil::detach" and event["ret"]:
        print(f"dmg-build: detach failed: {event['output']}", file=sys.stderr)
        # Root daemons hold these, so a plain lsof would list nothing. The
        # mount point is gone once the unmount half succeeded.
        paths = [path for path in held if os.path.exists(path)]
        # Without paths, lsof would list every open file on the host.
        if paths:
            subprocess.run(["sudo", "-n", "/usr/sbin/lsof", "-n", "-w", *paths], stdout=sys.stderr)


build_dmg(
    dmg,
    os.path.basename(app).removesuffix(".app"),
    settings_file=os.path.join(os.path.dirname(os.path.abspath(__file__)), "dmg.py"),
    defines={"app": app},
    # dmgbuild's command line default, which dmg.sh used before this driver.
    detach_retries=5,
    callback=callback,
)
