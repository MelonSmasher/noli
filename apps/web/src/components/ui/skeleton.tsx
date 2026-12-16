import { cva, type VariantProps } from "class-variance-authority";

import "~/brand/motion.css";
import { observeVisibleAnimation } from "~/lib/visibleAnimation";
import { cn } from "~/lib/utils";

const skeletonVariants = cva("", {
  variants: {
    shape: {
      block: "rounded-sm",
      card: "rounded-lg",
      pill: "rounded-full",
    },
  },
  defaultVariants: { shape: "block" },
});

/** An unlit dot matrix with a stepped lit sweep, shown once loading has lasted a moment (motion.css). */
function Skeleton({
  className,
  shape,
  ...props
}: Omit<React.ComponentProps<"div">, "ref"> & VariantProps<typeof skeletonVariants>) {
  return (
    <div
      ref={observeVisibleAnimation}
      className={cn(skeletonVariants({ shape }), className)}
      data-slot="skeleton"
      data-skeleton=""
      {...props}
    />
  );
}

export { Skeleton };
