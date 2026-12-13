import type { ConnConfig, Env } from "./api";

export const ENV_LABEL: Record<Env, string> = { dev: "DEV", staging: "STG", prod: "PROD" };

/** Colour dot plus, for tagged connections, a DEV/STG/PROD badge. */
export function EnvTag({ env, badge = true }: { env?: Env; badge?: boolean }) {
  return (
    <>
      <span className={`dot env-${env ?? "none"}`} aria-hidden="true" />
      {badge && env && <span className={`badge env-${env}`}>{ENV_LABEL[env]}</span>}
    </>
  );
}

export const connLabel = (c?: ConnConfig) => (c ? c.name : "?");
