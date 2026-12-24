import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import {
	DOCKER_PUSH_PROGRESS_EVENT,
	keelClient,
	normalizeKeelError,
	type KeelIpcError,
	type PruneSummary,
	type PullImageResult,
	type PullProgressEvent,
	type PushImageResult,
	type PushProgressEvent,
	type RegistryAuth
} from '$lib/ipc/client';
import {
	isEngineResync,
	type ContainerSummary,
	type DockerDeltaEvent,
	type ImageSummary,
	type VolumeSummary
} from '$lib/ipc/contracts';
import { debounceWithMaxWait } from '$lib/utils/debounce';
import { formatBytes } from './buildsNetworks.svelte';
import { engineStore } from './engine.svelte';
import { navStore } from './navigation.svelte';

const DOCKER_PULL_PROGRESS_EVENT = 'docker:pull-progress';

function isTauriRuntime(): boolean {
	return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

export interface ParsedImageTag {
	repository: string;
	tag: string;
	fullRef: string;
	isDangling: boolean;
}

/**
 * Safely splits a Docker repoTag string into repository and tag.
 * Dangling or `<none>:<none>` entries normalize to `<none>` / `<none>`
 * for safe plain-text rendering via Svelte interpolation.
 */
export function parseRepoTag(rawTag: string | undefined, dangling: boolean): ParsedImageTag {
	const trimmed = (rawTag ?? '').trim();
	if (dangling || !trimmed || trimmed === '<none>' || trimmed === '<none>:<none>') {
		return {
			repository: '<none>',
			tag: '<none>',
			fullRef: '<none>:<none>',
			isDangling: true
		};
	}

	// Find last colon after the last slash (handles registry ports like localhost:5000/app:v1)
	const lastSlash = trimmed.lastIndexOf('/');
	const lastColon = trimmed.lastIndexOf(':');
	if (lastColon > lastSlash) {
		const repository = trimmed.slice(0, lastColon) || '<none>';
		const tag = trimmed.slice(lastColon + 1) || '<none>';
		return {
			repository,
			tag,
			fullRef: `${repository}:${tag}`,
			isDangling: repository === '<none>' && tag === '<none>'
		};
	}

	return {
		repository: trimmed,
		tag: 'latest',
		fullRef: `${trimmed}:latest`,
		isDangling: false
	};
}

/**
 * Generates a clean suggested container name from an image repository and tag.
 */
export function suggestContainerName(image: ImageSummary): string {
	const parsed = parseRepoTag(image.repoTags[0], image.dangling);
	if (parsed.isDangling) {
		const shortId = image.id.replace(/^sha256:/, '').slice(0, 8);
		return `keel-${shortId || 'container'}`;
	}
	const base = parsed.repository.split('/').pop() ?? parsed.repository;
	const clean = base.toLowerCase().replace(/[^a-z0-9-]+/g, '-').replace(/^-+|-+$/g, '');
	return clean ? `keel-${clean}` : 'keel-container';
}

export function formatSizeCompact(bytes: number): string {
	if (!Number.isFinite(bytes) || bytes <= 0) return '0 MB';
	if (bytes < 1024) return `${Math.round(bytes)} B`;
	if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
	const mb = bytes / (1024 * 1024);
	if (mb >= 1024) {
		return `${(mb / 1024).toFixed(2)} GB`;
	}
	return `${Math.round(mb)} MB`;
}

export function formatRelativeTimestamp(epochInput: number): string {
	if (!Number.isFinite(epochInput) || epochInput <= 0) return 'Unknown';
	const epochSec = epochInput > 1e11 ? Math.floor(epochInput / 1000) : Math.floor(epochInput);
	const nowSec = Math.floor(Date.now() / 1000);
	const diff = Math.max(0, nowSec - epochSec);
	if (diff < 60) return 'Just now';
	if (diff < 3600) {
		const mins = Math.floor(diff / 60);
		return `${mins} min${mins === 1 ? '' : 's'} ago`;
	}
	if (diff < 86400) {
		const hours = Math.floor(diff / 3600);
		return `${hours} hour${hours === 1 ? '' : 's'} ago`;
	}
	const days = Math.floor(diff / 86400);
	if (days === 7) return '1 week ago';
	if (days < 30) return `${days} day${days === 1 ? '' : 's'} ago`;
	const months = Math.floor(days / 30);
	if (months < 12) return `${months} month${months === 1 ? '' : 's'} ago`;
	const years = Math.floor(months / 12);
	return `${years} year${years === 1 ? '' : 's'} ago`;
}

export function formatIsoDateShort(iso: string | null): string {
	if (!iso) return 'Unknown';
	const ms = Date.parse(iso);
	if (Number.isNaN(ms)) return iso;
	return formatRelativeTimestamp(Math.floor(ms / 1000));
}

export function formatReclaimedSpace(bytes: number): string {
	if (!Number.isFinite(bytes) || bytes <= 0) return '0 MB';
	const gb = bytes / (1024 * 1024 * 1024);
	if (gb >= 1) {
		return `${gb.toFixed(2)} GB`;
	}
	const mb = bytes / (1024 * 1024);
	if (mb >= 0.1) {
		return `${mb.toFixed(1)} MB`;
	}
	return formatBytes(bytes);
}

const nowEpoch = Math.floor(Date.now() / 1000);

const DEMO_IMAGES: ImageSummary[] = [
	{
		id: 'sha256:9f84b7d2c4a18f2b11a0c5e92e41d91a0e3f22b4f78a6510c2e3f4a5b6c7d8e9',
		repoTags: ['postgres:16-alpine'],
		sizeBytes: 248_512_512,
		createdAt: nowEpoch - 86400 * 6,
		inUse: true,
		dangling: false
	},
	{
		id: 'sha256:3c71a9e4f502b8d19e4a2c6b8f10d3e7a9b4c1d2e3f4a5b6c7d8e9f0a1b2c3d4',
		repoTags: ['redis:7-alpine'],
		sizeBytes: 42_991_616,
		createdAt: nowEpoch - 86400 * 11,
		inUse: true,
		dangling: false
	},
	{
		id: 'sha256:7d12e5b8c9a3f104e6b2d8a4c7f1e3b5a9d2c4f6e8a1b3c5d7e9f1a3b5c7d9e1',
		repoTags: ['keel-api:dev'],
		sizeBytes: 186_646_528,
		createdAt: nowEpoch - 3600 * 4,
		inUse: true,
		dangling: false
	},
	{
		id: 'sha256:5b21c8e3a7d9f401b2e6c8a4d1f3e5b7c9a2d4f6e8b1c3d5e7f9a1b3c5d7e9f2',
		repoTags: ['nginx:1.27-alpine'],
		sizeBytes: 47_185_920,
		createdAt: nowEpoch - 86400 * 19,
		inUse: false,
		dangling: false
	},
	{
		id: 'sha256:1a94d2f6b8c0e3a5d7f9b1c3e5a7d9f1b3c5e7a9d1f3b5c7e9a1d3f5b7c9e1a3',
		repoTags: ['<none>'],
		sizeBytes: 312_475_648,
		createdAt: nowEpoch - 86400 * 2,
		inUse: false,
		dangling: true
	},
	{
		id: 'sha256:8e43b1d5f7a9c2e4b6d8f0a2c4e6b8d0f2a4c6e8b0d2f4a6c8e0b2d4f6a8c0e2',
		repoTags: ['<none>'],
		sizeBytes: 164_626_432,
		createdAt: nowEpoch - 86400 * 5,
		inUse: false,
		dangling: true
	}
];

const DEMO_IMAGE_CONTAINERS: Record<string, string[]> = {
	'sha256:9f84b7d2c4a18f2b11a0c5e92e41d91a0e3f22b4f78a6510c2e3f4a5b6c7d8e9': ['keel-postgres'],
	'sha256:3c71a9e4f502b8d19e4a2c6b8f10d3e7a9b4c1d2e3f4a5b6c7d8e9f0a1b2c3d4': ['keel-redis'],
	'sha256:7d12e5b8c9a3f104e6b2d8a4c7f1e3b5a9d2c4f6e8a1b3c5d7e9f1a3b5c7d9e1': ['keel-api']
};

const DEMO_VOLUMES: VolumeSummary[] = [
	{
		name: 'keel_postgres_data',
		driver: 'local',
		mountpoint: '/var/lib/docker/volumes/keel_postgres_data/_data',
		sizeBytes: 536_870_912,
		inUse: true,
		createdAt: new Date(Date.now() - 86400_000 * 14).toISOString()
	},
	{
		name: 'keel_redis_cache',
		driver: 'local',
		mountpoint: '/var/lib/docker/volumes/keel_redis_cache/_data',
		sizeBytes: 28_311_552,
		inUse: true,
		createdAt: new Date(Date.now() - 86400_000 * 11).toISOString()
	},
	{
		name: 'legacy_minio_blobs',
		driver: 'local',
		mountpoint: '/var/lib/docker/volumes/legacy_minio_blobs/_data',
		sizeBytes: 184_549_376,
		inUse: false,
		createdAt: new Date(Date.now() - 86400_000 * 32).toISOString()
	},
	{
		name: 'tmp_seed_artifacts',
		driver: 'local',
		mountpoint: '/var/lib/docker/volumes/tmp_seed_artifacts/_data',
		sizeBytes: 62_914_560,
		inUse: false,
		createdAt: new Date(Date.now() - 86400_000 * 9).toISOString()
	}
];

const DEMO_VOLUME_CONTAINERS: Record<string, string[]> = {
	keel_postgres_data: ['keel-postgres'],
	keel_redis_cache: ['keel-redis']
};

function mapImageContainers(
	images: ImageSummary[],
	containers: ContainerSummary[]
): Record<string, string[]> {
	const map: Record<string, string[]> = {};
	for (const img of images) {
		const shortId = img.id.replace(/^sha256:/, '').slice(0, 12);
		const tagSet = new Set(img.repoTags.map((t) => t.toLowerCase()));
		const matched: string[] = [];
		for (const ctr of containers) {
			const cImg = ctr.image.toLowerCase();
			if (
				cImg === img.id.toLowerCase() ||
				cImg === shortId.toLowerCase() ||
				tagSet.has(cImg) ||
				tagSet.has(`${cImg}:latest`)
			) {
				if (!matched.includes(ctr.name)) {
					matched.push(ctr.name);
				}
			}
		}
		if (matched.length > 0) {
			map[img.id] = matched;
		}
	}
	return map;
}

function summarizeImageRemoveEntries(entries: string[]): { untagged: number; deleted: number } {
	let untagged = 0;
	let deleted = 0;
	for (const entry of entries) {
		if (entry.startsWith('untagged:')) {
			untagged += 1;
		} else if (entry.startsWith('deleted:')) {
			deleted += 1;
		}
	}
	return { untagged, deleted };
}

class ImagesVolumesStore {
	images = $state<ImageSummary[]>([]);
	imageContainers = $state<Record<string, string[]>>({});
	loadingImages = $state<boolean>(false);
	hasLoadedImages = $state<boolean>(false);
	pruningImages = $state<boolean>(false);
	lastImagesError = $state<string | null>(null);
	blockingImageError = $state<{ imageRef: string; detail: string } | null>(null);

	volumes = $state<VolumeSummary[]>([]);
	volumeContainers = $state<Record<string, string[]>>({});
	loadingVolumes = $state<boolean>(false);
	hasLoadedVolumes = $state<boolean>(false);
	pruningVolumes = $state<boolean>(false);
	lastVolumesError = $state<string | null>(null);
	blockingVolumeError = $state<{ volumeName: string; detail: string } | null>(null);

	private initializedImages = false;
	private initializedVolumes = false;

	danglingImages = $derived(this.images.filter((img) => img.dangling));
	danglingImageBytes = $derived(
		this.danglingImages.reduce((sum, img) => sum + img.sizeBytes, 0)
	);

	unusedVolumes = $derived(this.volumes.filter((vol) => !vol.inUse));
	unusedVolumeBytes = $derived(
		this.unusedVolumes.reduce((sum, vol) => sum + (vol.sizeBytes ?? 0), 0)
	);

	getImageContainers(imageId: string): string[] {
		return this.imageContainers[imageId] ?? [];
	}

	getVolumeContainers(volumeName: string): string[] {
		return this.volumeContainers[volumeName] ?? [];
	}

	clearBlockingImageError(): void {
		this.blockingImageError = null;
	}

	clearBlockingVolumeError(): void {
		this.blockingVolumeError = null;
	}

	async loadImages(force = false): Promise<void> {
		if (this.loadingImages) return;
		if (this.initializedImages && !force && !isTauriRuntime()) return;
		this.loadingImages = true;
		this.lastImagesError = null;
		try {
			if (isTauriRuntime()) {
				const [imgs, containers] = await Promise.all([
					keelClient.listImages(),
					keelClient.listContainers(true).catch(() => [] as ContainerSummary[])
				]);
				this.images = imgs;
				this.imageContainers = mapImageContainers(imgs, containers);
			} else if (!this.initializedImages) {
				this.images = [...DEMO_IMAGES];
				this.imageContainers = { ...DEMO_IMAGE_CONTAINERS };
			}
			this.initializedImages = true;
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			this.lastImagesError = normalized.detail
				? `${normalized.message} (${normalized.detail})`
				: normalized.message;
		} finally {
			this.hasLoadedImages = true;
			this.loadingImages = false;
		}
	}

	async pullImage(params: {
		image: string;
		tag?: string;
		auth?: RegistryAuth;
		onProgress?: (event: PullProgressEvent) => void;
		signal?: AbortSignal;
	}): Promise<PullImageResult | null> {
		const trimmedImage = params.image.trim();
		const trimmedTag = params.tag?.trim() || 'latest';

		if (!trimmedImage) {
			navStore.pushToast({
				tone: 'warning',
				title: 'Image reference required',
				detail: 'Enter a repository such as postgres or ghcr.io/org/app.'
			});
			return null;
		}

		if (!isTauriRuntime()) {
			const layers = ['a1f2c3d4e501', 'b4e6f8a0c202', 'c7d9e1f3a503'];
			const steps: PullProgressEvent[] = [
				{ id: null, status: `Pulling from ${trimmedImage}`, progress: null, current: null, total: null },
				{ id: layers[0]!, status: 'Pulling fs layer', progress: null, current: 0, total: 100 },
				{ id: layers[1]!, status: 'Pulling fs layer', progress: null, current: 0, total: 100 },
				{ id: layers[0]!, status: 'Downloading', progress: '14.2 MB / 28.4 MB', current: 50, total: 100 },
				{ id: layers[1]!, status: 'Downloading', progress: '9.8 MB / 19.6 MB', current: 50, total: 100 },
				{ id: layers[0]!, status: 'Pull complete', progress: null, current: 100, total: 100 },
				{ id: layers[1]!, status: 'Extracting', progress: '16.0 MB / 19.6 MB', current: 82, total: 100 },
				{ id: layers[2]!, status: 'Downloading', progress: '6.4 MB / 6.4 MB', current: 100, total: 100 },
				{ id: layers[1]!, status: 'Pull complete', progress: null, current: 100, total: 100 },
				{ id: layers[2]!, status: 'Pull complete', progress: null, current: 100, total: 100 },
				{
					id: null,
					status: `Status: Downloaded newer image for ${trimmedImage}:${trimmedTag}`,
					progress: null,
					current: 100,
					total: 100
				}
			];

			for (const ev of steps) {
				if (params.signal?.aborted) {
					navStore.pushToast({
						tone: 'info',
						title: 'Image pull cancelled',
						detail: `Aborted pull for ${trimmedImage}:${trimmedTag}.`
					});
					return null;
				}
				params.onProgress?.(ev);
				await new Promise((resolve) => setTimeout(resolve, 160));
			}

			if (params.signal?.aborted) {
				navStore.pushToast({
					tone: 'info',
					title: 'Image pull cancelled',
					detail: `Aborted pull for ${trimmedImage}:${trimmedTag}.`
				});
				return null;
			}

			const fullRef = `${trimmedImage}:${trimmedTag}`;
			const existing = this.images.find((i) => i.repoTags.includes(fullRef));
			if (!existing) {
				const newImg: ImageSummary = {
					id: `sha256:${Math.random().toString(16).slice(2).padEnd(64, 'a')}`,
					repoTags: [fullRef],
					sizeBytes: 68_157_440,
					createdAt: Math.floor(Date.now() / 1000),
					inUse: false,
					dangling: false
				};
				this.images = [newImg, ...this.images];
			}

			navStore.pushToast({
				tone: 'success',
				title: `Pulled ${fullRef}`,
				detail: 'Image is ready to run.'
			});

			return {
				image: trimmedImage,
				tag: trimmedTag,
				digest: 'sha256:demo000000000000000000000000000000000000000000000000000000000000',
				eventsReceived: steps.length
			};
		}

		let unlisten: UnlistenFn | null = null;
		let aborted = Boolean(params.signal?.aborted);
		const onAbort = (): void => {
			aborted = true;
			if (unlisten) {
				unlisten();
				unlisten = null;
			}
		};
		params.signal?.addEventListener('abort', onAbort, { once: true });

		try {
			const fn = await listen<PullProgressEvent>(DOCKER_PULL_PROGRESS_EVENT, (event) => {
				if (!aborted) {
					params.onProgress?.(event.payload);
				}
			});
			if (aborted || params.signal?.aborted) {
				aborted = true;
				fn();
				navStore.pushToast({
					tone: 'info',
					title: 'Image pull cancelled',
					detail: `Aborted pull for ${trimmedImage}:${trimmedTag}.`
				});
				return null;
			}
			unlisten = fn;

			const result = await keelClient.pullImage(trimmedImage, trimmedTag, params.auth);
			if (aborted) {
				navStore.pushToast({
					tone: 'info',
					title: 'Image pull cancelled',
					detail: `Stopped tracking pull for ${trimmedImage}:${trimmedTag}.`
				});
				return null;
			}

			await this.loadImages(true);
			navStore.pushToast({
				tone: 'success',
				title: `Pulled ${result.image}:${result.tag}`,
				detail: result.digest ? `Digest ${result.digest.slice(0, 19)}…` : 'Image downloaded.'
			});
			return result;
		} catch (err: unknown) {
			if (aborted) {
				navStore.pushToast({
					tone: 'info',
					title: 'Image pull cancelled',
					detail: `Aborted pull for ${trimmedImage}:${trimmedTag}.`
				});
				return null;
			}
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'danger',
				title: `Failed to pull ${trimmedImage}:${trimmedTag}`,
				detail: normalized.detail ?? normalized.message
			});
			return null;
		} finally {
			params.signal?.removeEventListener('abort', onAbort);
			if (unlisten) {
				unlisten();
			}
		}
	}

	async pushImage(params: {
		sourceImage: string;
		targetRepository: string;
		targetTag: string;
		registryProfileId?: string | null;
		onProgress?: (event: PushProgressEvent) => void;
		signal?: AbortSignal;
	}): Promise<{ result: PushImageResult | null; error: KeelIpcError | null; cancelled: boolean }> {
		const sourceImage = params.sourceImage.trim();
		const targetRepository = params.targetRepository.trim();
		const targetTag = params.targetTag.trim() || 'latest';
		const targetRef = `${targetRepository}:${targetTag}`;
		const pushId =
			typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
				? crypto.randomUUID()
				: `push-${Date.now()}-${Math.random().toString(16).slice(2, 8)}`;

		if (!sourceImage || !targetRepository) {
			return {
				result: null,
				error: normalizeKeelError({
					code: 'INVALID_IMAGE_REF',
					message: 'Source image and target repository are required.'
				}),
				cancelled: false
			};
		}

		if (!isTauriRuntime()) {
			const layers = ['f9a2b4c6d801', 'e1c3a5b7d902', 'a4d6f8b0c203'];
			const steps: PushProgressEvent[] = [
				{
					pushId,
					id: null,
					status: `The push refers to repository [${targetRepository}]`,
					progress: null,
					current: null,
					total: null
				},
				{ pushId, id: layers[0]!, status: 'Preparing', progress: null, current: 10, total: 100 },
				{ pushId, id: layers[1]!, status: 'Preparing', progress: null, current: 10, total: 100 },
				{
					pushId,
					id: layers[0]!,
					status: 'Pushing',
					progress: '18.4 MB / 36.8 MB',
					current: 50,
					total: 100
				},
				{
					pushId,
					id: layers[1]!,
					status: 'Pushing',
					progress: '12.0 MB / 24.0 MB',
					current: 50,
					total: 100
				},
				{ pushId, id: layers[0]!, status: 'Pushed', progress: null, current: 100, total: 100 },
				{ pushId, id: layers[2]!, status: 'Layer already exists', progress: null, current: 100, total: 100 },
				{ pushId, id: layers[1]!, status: 'Pushed', progress: null, current: 100, total: 100 },
				{
					pushId,
					id: null,
					status: `${targetTag}: digest: sha256:9c8b7a6f5e4d3c2b1a0987654321fedcba0123456789abcdef0123456789abcd size: 1784`,
					progress: null,
					current: 100,
					total: 100
				}
			];

			for (const ev of steps) {
				if (params.signal?.aborted) {
					navStore.pushToast({
						tone: 'info',
						title: 'Image push cancelled',
						detail: `Aborted push for ${targetRef}.`
					});
					return { result: null, error: null, cancelled: true };
				}
				params.onProgress?.(ev);
				await new Promise((resolve) => setTimeout(resolve, 140));
			}

			if (params.signal?.aborted) {
				return { result: null, error: null, cancelled: true };
			}

			const src = this.images.find(
				(i) => i.id === sourceImage || i.repoTags.includes(sourceImage)
			);
			if (src && !src.repoTags.includes(targetRef)) {
				this.images = this.images.map((i) =>
					i.id === src.id ? { ...i, repoTags: [...i.repoTags, targetRef] } : i
				);
			}

			const digest = 'sha256:9c8b7a6f5e4d3c2b1a0987654321fedcba0123456789abcdef0123456789abcd';
			navStore.pushToast({
				tone: 'success',
				title: `Pushed ${targetRef}`,
				detail: `Digest ${digest.slice(0, 19)}…`
			});

			return {
				result: {
					sourceImage,
					targetRef,
					digest,
					eventsReceived: steps.length
				},
				error: null,
				cancelled: false
			};
		}

		let unlisten: UnlistenFn | null = null;
		let aborted = Boolean(params.signal?.aborted);
		const onAbort = (): void => {
			aborted = true;
			void keelClient.cancelImagePush(pushId).catch(() => {});
			if (unlisten) {
				unlisten();
				unlisten = null;
			}
		};
		params.signal?.addEventListener('abort', onAbort, { once: true });

		try {
			const fn = await listen<PushProgressEvent>(DOCKER_PUSH_PROGRESS_EVENT, (event) => {
				if (!aborted && event.payload.pushId === pushId) {
					params.onProgress?.(event.payload);
				}
			});
			if (aborted || params.signal?.aborted) {
				aborted = true;
				fn();
				navStore.pushToast({
					tone: 'info',
					title: 'Image push cancelled',
					detail: `Aborted push for ${targetRef}.`
				});
				return { result: null, error: null, cancelled: true };
			}
			unlisten = fn;

			const result = await keelClient.pushImage({
				sourceImage,
				targetRepository,
				targetTag,
				registryProfileId: params.registryProfileId ?? null,
				pushId
			});

			if (aborted) {
				navStore.pushToast({
					tone: 'info',
					title: 'Image push cancelled',
					detail: `Stopped pushing ${targetRef}.`
				});
				return { result: null, error: null, cancelled: true };
			}

			await this.loadImages(true);
			navStore.pushToast({
				tone: 'success',
				title: `Pushed ${result.targetRef}`,
				detail: result.digest ? `Digest ${result.digest.slice(0, 19)}…` : 'Image pushed to registry.'
			});
			return { result, error: null, cancelled: false };
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			if (aborted || normalized.code === 'IMAGE_PUSH_CANCELLED') {
				navStore.pushToast({
					tone: 'info',
					title: 'Image push cancelled',
					detail: `Aborted push for ${targetRef}.`
				});
				return { result: null, error: null, cancelled: true };
			}
			navStore.pushToast({
				tone: 'danger',
				title: `Failed to push ${targetRef}`,
				detail: normalized.message,
				durationMs: 5200
			});
			return { result: null, error: normalized, cancelled: false };
		} finally {
			params.signal?.removeEventListener('abort', onAbort);
			if (unlisten) {
				unlisten();
			}
		}
	}

	async removeImage(
		image: ImageSummary,
		force = false
	): Promise<'removed' | 'multi-tagged' | 'in-use' | 'error'> {
		const parsed = parseRepoTag(image.repoTags[0], image.dangling);
		const blockers = this.getImageContainers(image.id);

		if ((image.inUse || blockers.length > 0) && !force) {
			const blockerLabel =
				blockers.length > 0 ? blockers.join(', ') : 'an attached container';
			const detail = `In Use · ${blockerLabel}. Stop and remove the container(s) before deleting ${parsed.fullRef}.`;
			this.blockingImageError = { imageRef: parsed.fullRef, detail };
			navStore.pushToast({
				tone: 'danger',
				title: `Cannot remove ${parsed.fullRef} (409 In Use)`,
				detail,
				durationMs: 5200
			});
			return 'in-use';
		}

		if (!isTauriRuntime()) {
			this.images = this.images.filter((item) => item.id !== image.id);
			if (image.dangling) {
				engineStore.reduceReclaimableBytes(image.sizeBytes);
			}
			this.blockingImageError = null;
			navStore.pushToast({
				tone: 'success',
				title: `Removed ${parsed.fullRef}`,
				detail: `Freed ${formatReclaimedSpace(image.sizeBytes)}.`
			});
			return 'removed';
		}

		try {
			const entries = await keelClient.removeImage(image.id, force, false);
			const summary = summarizeImageRemoveEntries(entries);
			this.images = this.images.filter((item) => item.id !== image.id);
			this.blockingImageError = null;
			void engineStore.refresh();
			const countsNote =
				summary.untagged > 0 || summary.deleted > 0
					? `${summary.untagged} untagged · ${summary.deleted} deleted · `
					: '';
			navStore.pushToast({
				tone: 'success',
				title: `${force ? 'Force removed' : 'Removed'} ${parsed.fullRef}`,
				detail: `${countsNote}Freed ${formatReclaimedSpace(image.sizeBytes)}.`
			});
			return 'removed';
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			if (normalized.code === 'IMAGE_MULTI_TAGGED') {
				return 'multi-tagged';
			}
			if (normalized.code === 'IMAGE_IN_USE') {
				const detail =
					normalized.detail ??
					`In Use · ${blockers.length > 0 ? blockers.join(', ') : 'active container'}.`;
				this.blockingImageError = { imageRef: parsed.fullRef, detail };
				navStore.pushToast({
					tone: 'danger',
					title: `Cannot remove ${parsed.fullRef} (409 In Use)`,
					detail,
					durationMs: 5200
				});
				return 'in-use';
			}
			navStore.pushToast({
				tone: 'danger',
				title: `Failed to remove ${parsed.fullRef}`,
				detail: normalized.detail ?? normalized.message
			});
			return 'error';
		}
	}

	async removeImageTags(
		image: ImageSummary,
		tags: string[]
	): Promise<{ ok: boolean; removedImage: boolean; untagged: number; deleted: number }> {
		const targetTags = [...new Set(tags.map((t) => t.trim()).filter((t) => t && t !== '<none>'))];
		if (targetTags.length === 0) {
			return { ok: false, removedImage: false, untagged: 0, deleted: 0 };
		}

		if (!isTauriRuntime()) {
			const tagSet = new Set(targetTags);
			const remaining = image.repoTags.filter((t) => !tagSet.has(t));
			if (remaining.length === 0) {
				this.images = this.images.filter((item) => item.id !== image.id);
			} else {
				this.images = this.images.map((item) =>
					item.id === image.id ? { ...item, repoTags: remaining } : item
				);
			}
			const removedImage = remaining.length === 0;
			navStore.pushToast({
				tone: 'success',
				title: removedImage
					? `Removed all ${targetTags.length} tags and deleted image`
					: `Untagged ${targetTags.length} tag${targetTags.length === 1 ? '' : 's'}`,
				detail: removedImage
					? `Freed ${formatReclaimedSpace(image.sizeBytes)}.`
					: `${remaining.length} tag${remaining.length === 1 ? '' : 's'} kept.`
			});
			return { ok: true, removedImage, untagged: targetTags.length, deleted: removedImage ? 1 : 0 };
		}

		try {
			const entries = await keelClient.removeImageTags(targetTags, false);
			const summary = summarizeImageRemoveEntries(entries);
			const tagSet = new Set(targetTags);
			const remaining = image.repoTags.filter((t) => !tagSet.has(t));
			const removedImage = remaining.length === 0 || summary.deleted > 0;
			if (removedImage) {
				this.images = this.images.filter((item) => item.id !== image.id);
			} else {
				await this.loadImages(true);
			}
			this.blockingImageError = null;
			void engineStore.refresh();
			navStore.pushToast({
				tone: 'success',
				title: removedImage
					? `Untagged ${summary.untagged || targetTags.length} & deleted image`
					: `Untagged ${summary.untagged || targetTags.length} tag(s)`,
				detail: `${summary.untagged || targetTags.length} untagged · ${summary.deleted} deleted${removedImage ? ` · Freed ${formatReclaimedSpace(image.sizeBytes)}` : ''}.`
			});
			return {
				ok: true,
				removedImage,
				untagged: summary.untagged || targetTags.length,
				deleted: summary.deleted
			};
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'danger',
				title: `Failed to untag ${image.repoTags[0] ?? image.id}`,
				detail: normalized.detail ?? normalized.message
			});
			return { ok: false, removedImage: false, untagged: 0, deleted: 0 };
		}
	}

	async removeImagesBulk(ids: string[]): Promise<{ removedIds: string[]; blockedCount: number }> {
		const removedIds: string[] = [];
		const blockedNames: string[] = [];
		let freedBytes = 0;
		let totalUntagged = 0;
		let totalDeleted = 0;

		for (const id of ids) {
			const img = this.images.find((item) => item.id === id);
			if (!img) continue;
			const parsed = parseRepoTag(img.repoTags[0], img.dangling);
			const blockers = this.getImageContainers(img.id);

			if (img.inUse || blockers.length > 0) {
				blockedNames.push(
					blockers.length > 0
						? `${parsed.fullRef} (In Use · ${blockers.join(', ')})`
						: `${parsed.fullRef} (In Use)`
				);
				continue;
			}

			if (!isTauriRuntime()) {
				removedIds.push(img.id);
				freedBytes += img.sizeBytes;
				totalUntagged += img.dangling ? 0 : img.repoTags.length;
				totalDeleted += 1;
			} else {
				try {
					const entries =
						!img.dangling && img.repoTags.length > 1
							? await keelClient.removeImageTags(img.repoTags, false)
							: await keelClient.removeImage(img.id, false, false);
					const summary = summarizeImageRemoveEntries(entries);
					totalUntagged += summary.untagged;
					totalDeleted += summary.deleted;
					removedIds.push(img.id);
					freedBytes += img.sizeBytes;
				} catch (err: unknown) {
					const normalized = normalizeKeelError(err);
					blockedNames.push(
						`${parsed.fullRef} (${normalized.detail ?? normalized.message})`
					);
				}
			}
		}

		if (removedIds.length > 0) {
			const removedSet = new Set(removedIds);
			const danglingFreed = this.images
				.filter((i) => removedSet.has(i.id) && i.dangling)
				.reduce((acc, i) => acc + i.sizeBytes, 0);
			this.images = this.images.filter((i) => !removedSet.has(i.id));
			if (isTauriRuntime()) {
				void engineStore.refresh();
			} else if (danglingFreed > 0) {
				engineStore.reduceReclaimableBytes(danglingFreed);
			}
		}

		const countDetail = `${totalUntagged} untagged · ${totalDeleted} deleted · Freed ${formatReclaimedSpace(freedBytes)}.`;
		if (blockedNames.length > 0) {
			this.blockingImageError = {
				imageRef: `${blockedNames.length} image(s)`,
				detail: `Skipped in-use image(s): ${blockedNames.join('; ')}`
			};
			navStore.pushToast({
				tone: removedIds.length > 0 ? 'warning' : 'danger',
				title:
					removedIds.length > 0
						? `Removed ${removedIds.length} image(s); ${blockedNames.length} in-use skipped`
						: `Skipped ${blockedNames.length} in-use image(s)`,
				detail: removedIds.length > 0 ? `${countDetail} Skipped: ${blockedNames.join(', ')}` : blockedNames.join(', '),
				durationMs: 5200
			});
		} else if (removedIds.length > 0) {
			this.blockingImageError = null;
			navStore.pushToast({
				tone: 'success',
				title: `Removed ${removedIds.length} image(s)`,
				detail: countDetail
			});
		}

		return { removedIds, blockedCount: blockedNames.length };
	}

	async pruneDanglingImages(): Promise<PruneSummary | null> {
		if (this.pruningImages) return null;

		if (this.danglingImages.length === 0) {
			navStore.pushToast({
				tone: 'info',
				title: 'Nothing to prune',
				detail: 'No dangling <none>:<none> images found.'
			});
			return null;
		}

		this.pruningImages = true;
		try {
			let summary: PruneSummary;
			if (isTauriRuntime()) {
				summary = await keelClient.pruneReclaimable({
					pruneContainers: false,
					pruneImages: true,
					pruneAllUnusedImages: false,
					pruneVolumes: false
				});
				await this.loadImages(true);
				await engineStore.refresh();
			} else {
				const count = this.danglingImages.length;
				const reclaimed = this.danglingImageBytes;
				this.images = this.images.filter((img) => !img.dangling);
				engineStore.reduceReclaimableBytes(reclaimed);
				summary = {
					containersDeleted: 0,
					imagesDeleted: count,
					volumesDeleted: 0,
					spaceReclaimedBytes: reclaimed
				};
			}

			if (summary.imagesDeleted === 0 && summary.spaceReclaimedBytes === 0) {
				navStore.pushToast({
					tone: 'info',
					title: 'Nothing to prune',
					detail: 'No dangling image layers were reclaimed.'
				});
			} else {
				navStore.pushToast({
					tone: 'success',
					title: `Pruned ${summary.imagesDeleted} dangling image(s)`,
					detail: `Reclaimed ${formatReclaimedSpace(summary.spaceReclaimedBytes)} of disk space.`
				});
			}
			return summary;
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'danger',
				title: 'Image prune failed',
				detail: normalized.detail ?? normalized.message
			});
			return null;
		} finally {
			this.pruningImages = false;
		}
	}

	async loadVolumes(force = false): Promise<void> {
		if (this.loadingVolumes) return;
		if (this.initializedVolumes && !force && !isTauriRuntime()) return;
		this.loadingVolumes = true;
		this.lastVolumesError = null;
		try {
			if (isTauriRuntime()) {
				const known = new Map(this.volumes.map((v) => [v.name, v.sizeBytes]));
				const vols = await keelClient.listVolumes();
				this.volumes = vols.map((v) => ({
					...v,
					sizeBytes: v.sizeBytes ?? known.get(v.name) ?? null
				}));
				this.volumeContainers = Object.fromEntries(vols.map((v) => [v.name, v.usedBy ?? []]));
			} else if (!this.initializedVolumes) {
				this.volumes = [...DEMO_VOLUMES];
				this.volumeContainers = { ...DEMO_VOLUME_CONTAINERS };
			}
			this.initializedVolumes = true;
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			this.lastVolumesError = normalized.detail
				? `${normalized.message} (${normalized.detail})`
				: normalized.message;
		} finally {
			this.hasLoadedVolumes = true;
			this.loadingVolumes = false;
		}
	}

	/** Fills in the sizes afterwards: Docker needs time to measure them, the list does not wait. */
	async loadVolumeSizes(): Promise<void> {
		if (!isTauriRuntime() || !engineStore.engineOnline) return;
		try {
			const sizes = new Map(
				(await keelClient.listVolumes(true)).map((v) => [v.name, v.sizeBytes])
			);
			this.volumes = this.volumes.map((v) => ({
				...v,
				sizeBytes: sizes.get(v.name) ?? v.sizeBytes
			}));
		} catch {
			// The page shows '-' for an unknown size; the list itself reports engine errors.
		}
	}

	/** Reloads the open page when images, volumes or the containers using them change. */
	startDeltaListener(page: 'images' | 'volumes'): () => void {
		if (!isTauriRuntime()) return () => {};
		const entity = page === 'images' ? 'image' : 'volume';
		const reload = debounceWithMaxWait(
			() => void (page === 'images' ? this.loadImages(true) : this.loadVolumes(true)),
			400,
			2000
		);
		const unlisten = listen<DockerDeltaEvent>('docker:delta-event', ({ payload }) => {
			if (payload.entityType === entity || payload.entityType === 'container' || isEngineResync(payload)) {
				reload.call();
			}
		});
		return () => {
			reload.cancel();
			void unlisten.then((stop) => stop());
		};
	}

	async removeVolume(volume: VolumeSummary): Promise<boolean> {
		const blockers = this.getVolumeContainers(volume.name);
		if (volume.inUse) {
			const blockerLabel =
				blockers.length > 0 ? blockers.join(', ') : 'an attached container';
			const detail = `In Use · ${blockerLabel}. Stop and detach the container before deleting volume '${volume.name}'.`;
			this.blockingVolumeError = { volumeName: volume.name, detail };
			navStore.pushToast({
				tone: 'warning',
				title: `Volume '${volume.name}' is in use`,
				detail,
				durationMs: 5200
			});
			return false;
		}

		if (!isTauriRuntime()) {
			this.volumes = this.volumes.filter((item) => item.name !== volume.name);
			if (volume.sizeBytes) {
				engineStore.reduceReclaimableBytes(volume.sizeBytes);
			}
			this.blockingVolumeError = null;
			navStore.pushToast({
				tone: 'success',
				title: `Removed volume '${volume.name}'`,
				detail: volume.sizeBytes
					? `Freed ${formatReclaimedSpace(volume.sizeBytes)}.`
					: 'Persistent volume deleted.'
			});
			return true;
		}

		try {
			await keelClient.removeVolume(volume.name, false);
			this.volumes = this.volumes.filter((item) => item.name !== volume.name);
			this.blockingVolumeError = null;
			void engineStore.refresh();
			navStore.pushToast({
				tone: 'success',
				title: `Removed volume '${volume.name}'`,
				detail: volume.sizeBytes
					? `Freed ${formatReclaimedSpace(volume.sizeBytes)}.`
					: 'Persistent volume deleted.'
			});
			return true;
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			if (normalized.code === 'VOLUME_IN_USE') {
				const detail =
					normalized.detail ??
					`In Use · ${blockers.length > 0 ? blockers.join(', ') : 'active container'}.`;
				this.blockingVolumeError = { volumeName: volume.name, detail };
				navStore.pushToast({
					tone: 'danger',
					title: `Volume '${volume.name}' is in use (409)`,
					detail,
					durationMs: 5200
				});
			} else {
				navStore.pushToast({
					tone: 'danger',
					title: `Failed to remove '${volume.name}'`,
					detail: normalized.detail ?? normalized.message
				});
			}
			return false;
		}
	}

	async removeVolumesBulk(names: string[]): Promise<{ removedNames: string[]; blockedCount: number }> {
		const removedNames: string[] = [];
		const blocked: string[] = [];
		let freedBytes = 0;

		for (const name of names) {
			const vol = this.volumes.find((v) => v.name === name);
			if (!vol) continue;
			const blockers = this.getVolumeContainers(vol.name);

			if (vol.inUse) {
				blocked.push(
					blockers.length > 0
						? `${vol.name} (In Use · ${blockers.join(', ')})`
						: `${vol.name} (In Use)`
				);
				continue;
			}

			if (!isTauriRuntime()) {
				removedNames.push(vol.name);
				freedBytes += vol.sizeBytes ?? 0;
			} else {
				try {
					await keelClient.removeVolume(vol.name, false);
					removedNames.push(vol.name);
					freedBytes += vol.sizeBytes ?? 0;
				} catch (err: unknown) {
					const normalized = normalizeKeelError(err);
					blocked.push(`${vol.name} (${normalized.detail ?? normalized.message})`);
				}
			}
		}

		if (removedNames.length > 0) {
			const removedSet = new Set(removedNames);
			this.volumes = this.volumes.filter((v) => !removedSet.has(v.name));
			if (isTauriRuntime()) {
				void engineStore.refresh();
			} else if (freedBytes > 0) {
				engineStore.reduceReclaimableBytes(freedBytes);
			}
		}

		if (blocked.length > 0) {
			this.blockingVolumeError = {
				volumeName: `${blocked.length} volume(s)`,
				detail: `Protected from deletion (In Use): ${blocked.join('; ')}`
			};
			navStore.pushToast({
				tone: removedNames.length > 0 ? 'warning' : 'danger',
				title:
					removedNames.length > 0
						? `Removed ${removedNames.length} volume(s); ${blocked.length} in use`
						: `Blocked ${blocked.length} in-use volume(s)`,
				detail: blocked.join(', '),
				durationMs: 5200
			});
		} else if (removedNames.length > 0) {
			this.blockingVolumeError = null;
			navStore.pushToast({
				tone: 'success',
				title: `Removed ${removedNames.length} volume(s)`,
				detail:
					freedBytes > 0
						? `Freed ${formatReclaimedSpace(freedBytes)}.`
						: 'Selected unused volumes deleted.'
			});
		}

		return { removedNames, blockedCount: blocked.length };
	}

	async pruneUnusedVolumes(): Promise<PruneSummary | null> {
		if (this.pruningVolumes) return null;

		if (this.unusedVolumes.length === 0) {
			navStore.pushToast({
				tone: 'info',
				title: 'Nothing to prune',
				detail: 'All existing Docker volumes are currently attached to containers.'
			});
			return null;
		}

		this.pruningVolumes = true;
		try {
			let summary: PruneSummary;
			if (isTauriRuntime()) {
				summary = await keelClient.pruneReclaimable({
					pruneContainers: false,
					pruneImages: false,
					pruneAllUnusedImages: false,
					pruneVolumes: true
				});
				await this.loadVolumes(true);
				await engineStore.refresh();
			} else {
				const count = this.unusedVolumes.length;
				const reclaimed = this.unusedVolumeBytes;
				this.volumes = this.volumes.filter((v) => v.inUse);
				engineStore.reduceReclaimableBytes(reclaimed);
				summary = {
					containersDeleted: 0,
					imagesDeleted: 0,
					volumesDeleted: count,
					spaceReclaimedBytes: reclaimed
				};
			}

			if (summary.volumesDeleted === 0 && summary.spaceReclaimedBytes === 0) {
				navStore.pushToast({
					tone: 'info',
					title: 'Nothing to prune',
					detail: 'No unused volumes were reclaimed.'
				});
			} else {
				navStore.pushToast({
					tone: 'success',
					title: `Pruned ${summary.volumesDeleted} unused volume(s)`,
					detail: `Reclaimed ${formatReclaimedSpace(summary.spaceReclaimedBytes)} of disk space.`
				});
			}
			return summary;
		} catch (err: unknown) {
			const normalized = normalizeKeelError(err);
			navStore.pushToast({
				tone: 'danger',
				title: 'Volume prune failed',
				detail: normalized.detail ?? normalized.message
			});
			return null;
		} finally {
			this.pruningVolumes = false;
		}
	}
}

export const imagesVolumesStore = new ImagesVolumesStore();
