// DEPRECATED (2026-12-07): the legacy frontend (apps/admin) is deprecated and frozen.
// The active frontend is apps/web_new/. Do not change or build on this file —
// make the change in apps/web_new/ instead.
declare module "next/navigation" {
  export function useRouter(): {
    push: (to: string) => void;
    replace: (to: string) => void;
    back: () => void;
    forward: () => void;
    refresh: () => void;
    prefetch: (to: string) => Promise<void> | void;
  };

  export function usePathname(): string;
  export function useSearchParams(): URLSearchParams;
}
