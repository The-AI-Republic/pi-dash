// DEPRECATED (2026-12-07): the legacy frontend (apps/admin) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.
declare module "next/link" {
  type Props = React.ComponentProps<"a"> & {
    href: string;
    replace?: boolean;
    prefetch?: boolean;
    scroll?: boolean;
    shallow?: boolean;
  };

  const Link: React.FC<Props>;
  export default Link;
}
