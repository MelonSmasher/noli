import { createSubscriber } from "svelte/reactivity";

let current = Date.now();
// One interval for every live timer in the window, armed only while one is read from an effect.
const subscribe = createSubscriber(update => {
  const tick = () => { current = Date.now(); update(); };
  tick();
  const id = setInterval(tick, 1000);
  return () => clearInterval(id);
});

/** The shared one-second clock behind the timeline's "Working for" timer (noli#338). Read only while shown. */
export const secondClock = { get now() { subscribe(); return current; } };
