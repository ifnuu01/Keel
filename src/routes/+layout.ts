import type { LayoutLoad } from './$types';

export const prerender = true;
export const ssr = false;

export const load: LayoutLoad = async ({ url }) => {
	if (import.meta.env.DEV || import.meta.env.VITE_KEEL_MOCK === '1') {
		if (typeof window !== 'undefined') {
			const { maybeInstallMockIpc } = await import('$lib/ipc/mock');
			await maybeInstallMockIpc(url.searchParams.get('mock'));
		}
	}
	return {};
};
