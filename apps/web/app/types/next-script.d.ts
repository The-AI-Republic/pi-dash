// DEPRECATED (2026-12-07): the legacy frontend (apps/web) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.
declare module "next/script" {
  type ScriptProps = {
    src?: string;
    id?: string;
    strategy?: "beforeInteractive" | "afterInteractive" | "lazyOnload" | "worker";
    onLoad?: () => void;
    onError?: () => void;
    children?: string;
    defer?: boolean;
    [key: string]: any;
  };

  const Script: React.FC<ScriptProps>;
  export default Script;
}
