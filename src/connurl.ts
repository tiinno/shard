/** Move `user:password@` out of a database URL. The parts found come back decoded; the rest is left as typed. */
export function splitUrl(url: string): { url: string; user?: string; password?: string } {
  // The last @ before the path ends the credentials, so an unescaped @ in a password still works.
  const m = /^\s*([a-z][a-z0-9+.-]*:\/\/)([^/?#]*)@(.*)$/i.exec(url);
  if (!m) return { url };
  const [, scheme, credentials, rest] = m;
  const colon = credentials.indexOf(":");
  const user = colon < 0 ? credentials : credentials.slice(0, colon);
  const password = colon < 0 ? "" : credentials.slice(colon + 1);
  return { url: scheme + rest, user: decode(user) || undefined, password: decode(password) || undefined };
}

/** Put a username into a URL that has none. */
export function withUser(url: string, user: string): string {
  return user ? url.replace(/^\s*([a-z][a-z0-9+.-]*:\/\/)/i, (scheme) => `${scheme}${encodeURIComponent(user)}@`) : url;
}

function decode(s: string) {
  try {
    return decodeURIComponent(s);
  } catch {
    return s; // a bare % that was never meant as an escape
  }
}
