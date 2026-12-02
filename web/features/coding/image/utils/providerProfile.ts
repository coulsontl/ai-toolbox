import type { ImageProviderKind } from '../services/imageApi';

export interface ImageParameterVisibility {
  size: boolean;
  quality: boolean;
  outputFormat: boolean;
  moderation: boolean;
  outputCompression: boolean;
}

interface ImageProviderProfile {
  kind: ImageProviderKind;
  label: string;
  supportsCustomPaths: boolean;
  defaultBaseUrl?: string;
  parameterVisibility: ImageParameterVisibility;
  usesModelProfileVisibility: boolean;
  maxReferenceImages?: number;
  referenceMimeTypes?: string[];
}

export const DEFAULT_MAX_REFERENCE_IMAGES = 16;

export const DEFAULT_IMAGE_PARAMETER_VISIBILITY: ImageParameterVisibility = {
  size: true,
  quality: true,
  outputFormat: true,
  moderation: true,
  outputCompression: true,
};

export const GEMINI_NATIVE_PARAMETER_VISIBILITY: ImageParameterVisibility = {
  size: true,
  quality: false,
  outputFormat: false,
  moderation: false,
  outputCompression: false,
};

export const OPENAI_RESPONSES_PARAMETER_VISIBILITY: ImageParameterVisibility = {
  size: true,
  quality: true,
  outputFormat: true,
  moderation: false,
  outputCompression: true,
};

export const IMAGE_PROVIDER_PROFILES: Record<ImageProviderKind, ImageProviderProfile> = {
  openai_compatible: {
    kind: 'openai_compatible',
    label: 'OpenAI Compatible',
    supportsCustomPaths: true,
    parameterVisibility: DEFAULT_IMAGE_PARAMETER_VISIBILITY,
    usesModelProfileVisibility: true,
  },
  minimax: {
    kind: 'minimax',
    label: 'MiniMax image-01',
    supportsCustomPaths: false,
    defaultBaseUrl: 'https://api.minimax.io',
    parameterVisibility: {
      size: false,
      quality: false,
      outputFormat: false,
      moderation: false,
      outputCompression: false,
    },
    usesModelProfileVisibility: false,
    maxReferenceImages: 1,
    referenceMimeTypes: ['image/jpeg', 'image/jpg', 'image/png'],
  },
  gemini: {
    kind: 'gemini',
    label: 'Gemini',
    supportsCustomPaths: false,
    defaultBaseUrl: 'https://generativelanguage.googleapis.com/v1beta',
    parameterVisibility: GEMINI_NATIVE_PARAMETER_VISIBILITY,
    usesModelProfileVisibility: false,
  },
  openai_responses: {
    kind: 'openai_responses',
    label: 'OpenAI Responses',
    supportsCustomPaths: false,
    parameterVisibility: OPENAI_RESPONSES_PARAMETER_VISIBILITY,
    usesModelProfileVisibility: false,
  },
};

const IMAGE_PROVIDER_KIND_OPTION_ORDER: ImageProviderKind[] = [
  'gemini',
  'openai_compatible',
  'openai_responses',
  'minimax',
];

export const IMAGE_PROVIDER_KIND_OPTIONS = IMAGE_PROVIDER_KIND_OPTION_ORDER.map(
  (providerKind) => {
    const profile = IMAGE_PROVIDER_PROFILES[providerKind];
    return {
    value: profile.kind,
    label: profile.label,
    };
  }
);

export const getImageProviderProfile = (
  providerKind: ImageProviderKind
): ImageProviderProfile => IMAGE_PROVIDER_PROFILES[providerKind];

export const getImageReferenceLimit = (providerKind: ImageProviderKind): number =>
  IMAGE_PROVIDER_PROFILES[providerKind].maxReferenceImages ?? DEFAULT_MAX_REFERENCE_IMAGES;

export const isImageReferenceMimeTypeAllowed = (
  providerKind: ImageProviderKind,
  mimeType: string
): boolean => {
  const allowedMimeTypes = IMAGE_PROVIDER_PROFILES[providerKind].referenceMimeTypes;
  if (!allowedMimeTypes || !mimeType) {
    return true;
  }

  return allowedMimeTypes.includes(mimeType);
};
