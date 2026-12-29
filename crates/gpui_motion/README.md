# GPUI motion

This optional crate builds on GPUI. Use `Presence` with a stable element ID
around a conditional child. Keep the wrapper mounted while the child exits.
The departing child's paint remains at its last painted position, then fades
and can scale or move. It no longer participates in layout, input, or
accessibility. For a keyed list, keep a wrapper for each key that should exit.
An `overflow_hidden` container whose height depends solely on the leaving child collapses immediately when the child unmounts unless it retains space for the exit ghost.

`Spring` advances a scalar position and velocity under a constant target.
`OklabSpring` applies the same model to perceptual color and alpha.
`VelocityTracker` estimates pointer or scroll velocity and `Stagger` computes
bounded delays for an ordered set of items. Pass the app's reduced motion
preference to motion helpers when advancing animations.
