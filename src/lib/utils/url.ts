/**
 * Returns true only when `rawUrl` parses as an `http:` or `https:` URL.
 */
export function isSafeHttpUrl(rawUrl: string): boolean {
	const trimmed = rawUrl.trim();
	if (!trimmed) return false;
	try {
		const parsed = new URL(trimmed);
		return parsed.protocol === 'http:' || parsed.protocol === 'https:';
	} catch {
		return false;
	}
}
