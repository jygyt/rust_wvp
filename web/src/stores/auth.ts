export type Me = {
  user: string | null;
  setup: boolean;
  permissions?: string[];
  roles?: string[];
};

export type UserCapabilities = {
  canList: boolean;
  canAdd: boolean;
  canPlay: boolean;
  canPtz: boolean;
  canSip: boolean;
  canUsers: boolean;
};

export function hasPermission(me: Me | null | undefined, action: string): boolean {
  const perms = me?.permissions;
  if (!perms || perms.length === 0) return false;
  return perms.includes("*") || perms.includes(action);
}

export function hasAnyPermission(
  me: Me | null | undefined,
  actions: readonly string[],
): boolean {
  return actions.some((action) => hasPermission(me, action));
}

export function deriveCapabilities(me: Me | null | undefined): UserCapabilities {
  return {
    canList: hasPermission(me, "device:list"),
    canAdd: hasPermission(me, "device:add"),
    canPlay: hasPermission(me, "live:play"),
    canPtz: hasPermission(me, "ptz:control"),
    canSip: hasPermission(me, "sip:configure"),
    canUsers: hasPermission(me, "user:manage"),
  };
}
