import { NoliDotMark } from "../components/brand/NoliDotMark";

export function MeshMark() {
  return (
    <svg aria-hidden viewBox="0 0 120 94" className="h-20 w-28" fill="currentColor">
      <path
        d="M60 14 17 77H103Z M60 14V36 M17 77 41 60 M103 77 79 60"
        stroke="var(--instrument-lit)"
        strokeWidth="4"
        strokeDasharray="1 6"
        strokeLinecap="round"
        fill="none"
      />
      {[
        [60, 14],
        [17, 77],
        [103, 77],
      ].map(([x, y]) => (
        <g key={x} transform={`translate(${x},${y})`}>
          <circle
            r="11"
            fill="var(--background)"
            stroke="currentColor"
            strokeWidth="4"
            strokeDasharray="1 5.28"
            strokeLinecap="round"
          />
          <circle r="3" fill="var(--instrument-lit)" />
        </g>
      ))}
      <NoliDotMark x={41} y={39} width={34} height={22} />
    </svg>
  );
}
export function TailscaleMark() {
  return (
    <svg aria-hidden viewBox="0 0 24 24" className="size-5" fill="currentColor">
      {Array.from({ length: 9 }, (_, i) => (
        <circle
          key={i}
          cx={3 + 9 * (i % 3)}
          cy={3 + 9 * Math.floor(i / 3)}
          r={3}
          fillOpacity={[3, 4, 5, 7].includes(i) ? 1 : 0.25}
        />
      ))}
    </svg>
  );
}
