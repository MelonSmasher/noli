import type { SVGProps } from "react";

// Noli's mark (the Noli repository's assets/brand/noli-mark-evergruv-*.svg), cropped to its bounds.
// Every caller renders it at icon size, where the full wordmark would be illegible.
export function NoliWordmark(props: SVGProps<SVGSVGElement>) {
  return (
    <svg {...props} viewBox="-7.68 35.52 93.68 52.48" xmlns="http://www.w3.org/2000/svg">
      <path
        d="M34 36H55A21 21 0 0 1 76 57V72A4 4 0 0 0 80 76A6 6 0 0 1 80 88A16 16 0 0 1 64 72V57A9 9 0 0 0 55 48H40V82A6 6 0 0 1 28 82V42A6 6 0 0 1 34 36Z"
        fill="currentColor"
      />
      <circle cx="15.5" cy="42" r="6.48" fill="currentColor" />
      <circle cx="-2.5" cy="42" r="5.18" fill="currentColor" />
    </svg>
  );
}
