/** Element names used by the brand artwork. */
export type SvgTag =
  | "svg" | "g" | "defs" | "mask" | "clipPath" | "linearGradient" | "stop"
  | "path" | "circle" | "ellipse" | "rect";

/**
 * One SVG element as data. Attribute values are the exact SVG attribute text
 * (`r: ".7"`, not `0.7`) in drawing order, so markup produced from the data
 * is byte-for-byte the artwork it was taken from.
 */
export interface SvgNode {
  readonly tag: SvgTag;
  readonly attrs: Readonly<Record<string, string>>;
  readonly children?: readonly SvgNode[];
}

const ESCAPES: Readonly<Record<string, string>> = { "&": "&amp;", "\"": "&quot;", "<": "&lt;" };

/** Serializes an element tree as XML markup; empty elements are self-closing. */
export function svgMarkup(node: SvgNode): string {
  const attrs = Object.entries(node.attrs).map(([name, value]) => ` ${name}="${value.replace(/[&"<]/g, char => ESCAPES[char]!)}"`).join("");
  return node.children?.length
    ? `<${node.tag}${attrs}>${node.children.map(svgMarkup).join("")}</${node.tag}>`
    : `<${node.tag}${attrs}/>`;
}
