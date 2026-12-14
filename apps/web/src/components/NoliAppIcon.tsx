// The production icon, as GitHub shows the Noli app, whatever this build's channel.
import appIconUrl from "../../../../assets/prod/noli-black-web-apple-touch-180.png";

export function NoliAppIcon(props: { readonly className?: string }) {
  return <img src={appIconUrl} alt="" className={props.className} />;
}
