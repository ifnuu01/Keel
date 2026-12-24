export interface Debounced {
	call(): void;
	cancel(): void;
}

/**
 * Runs `fn` once `waitMs` pass without a call, but never later than `maxWaitMs` after the first
 * one. A plain debounce never fires while events keep arriving faster than its delay.
 */
export function debounceWithMaxWait(fn: () => void, waitMs: number, maxWaitMs: number): Debounced {
	let timer: ReturnType<typeof setTimeout> | null = null;
	let deadline = 0;

	function cancel(): void {
		if (timer) clearTimeout(timer);
		timer = null;
	}

	return {
		call(): void {
			const now = Date.now();
			if (!timer) deadline = now + maxWaitMs;
			cancel();
			timer = setTimeout(
				() => {
					timer = null;
					fn();
				},
				Math.max(0, Math.min(waitMs, deadline - now))
			);
		},
		cancel
	};
}
