# Changelog

## Unreleased

- On X11 servers that enable detectable auto-repeat, GPUI marks repeat key presses as held so apps can distinguish them from fresh presses. The mark survives focus changes and slow input methods. `OMARCHY-PATCHES.md` names the cases in which it can be wrong.
