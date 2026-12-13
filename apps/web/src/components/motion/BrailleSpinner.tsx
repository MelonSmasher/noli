import "~/brand/motion.css";
import { observeVisibleAnimation } from "~/lib/visibleAnimation";

/**
 * The braille activity spinner: an empty `<svg>` so parent `svg` sizing rules still apply, painted
 * in the text colour through a stepped round-dot mask. `running` slows it to one cycle a second.
 */
export function BrailleSpinner({
  running = false,
  ...props
}: React.ComponentPropsWithoutRef<"svg"> & { running?: boolean }) {
  return (
    <svg
      width={24}
      height={24}
      ref={observeVisibleAnimation}
      data-braille-spinner={running ? "running" : ""}
      {...props}
    />
  );
}
