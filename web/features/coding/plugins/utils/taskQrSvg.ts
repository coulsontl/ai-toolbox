/**
 * Zero-dependency ISO/IEC 18004 QR Code encoder (byte mode, ECC level M).
 *
 * Task scripts may return `qrText` (for example a login QR payload) that must
 * stay on the machine. Encoding it locally avoids handing the payload to an
 * online QR service. Supports versions 1-16 (up to 450 UTF-8 bytes).
 */

interface QrVersionSpec {
  version: number;
  size: number;
  totalCodewords: number;
  ecPerBlock: number;
  blocks: Array<{ count: number; dataCodewords: number }>;
  alignmentCenters: number[];
}

const SPECS_M: QrVersionSpec[] = [
  { version: 1, size: 21, totalCodewords: 26, ecPerBlock: 10, blocks: [{ count: 1, dataCodewords: 16 }], alignmentCenters: [] },
  { version: 2, size: 25, totalCodewords: 44, ecPerBlock: 16, blocks: [{ count: 1, dataCodewords: 28 }], alignmentCenters: [6, 18] },
  { version: 3, size: 29, totalCodewords: 70, ecPerBlock: 26, blocks: [{ count: 1, dataCodewords: 44 }], alignmentCenters: [6, 22] },
  { version: 4, size: 33, totalCodewords: 100, ecPerBlock: 18, blocks: [{ count: 2, dataCodewords: 32 }], alignmentCenters: [6, 26] },
  { version: 5, size: 37, totalCodewords: 134, ecPerBlock: 24, blocks: [{ count: 2, dataCodewords: 43 }], alignmentCenters: [6, 30] },
  { version: 6, size: 41, totalCodewords: 172, ecPerBlock: 16, blocks: [{ count: 4, dataCodewords: 27 }], alignmentCenters: [6, 34] },
  { version: 7, size: 45, totalCodewords: 196, ecPerBlock: 18, blocks: [{ count: 4, dataCodewords: 31 }], alignmentCenters: [6, 22, 38] },
  { version: 8, size: 49, totalCodewords: 242, ecPerBlock: 22, blocks: [{ count: 2, dataCodewords: 38 }, { count: 2, dataCodewords: 39 }], alignmentCenters: [6, 24, 42] },
  { version: 9, size: 53, totalCodewords: 292, ecPerBlock: 22, blocks: [{ count: 3, dataCodewords: 36 }, { count: 2, dataCodewords: 37 }], alignmentCenters: [6, 26, 46] },
  { version: 10, size: 57, totalCodewords: 346, ecPerBlock: 26, blocks: [{ count: 4, dataCodewords: 43 }, { count: 1, dataCodewords: 44 }], alignmentCenters: [6, 28, 50] },
  { version: 11, size: 61, totalCodewords: 404, ecPerBlock: 30, blocks: [{ count: 1, dataCodewords: 50 }, { count: 4, dataCodewords: 51 }], alignmentCenters: [6, 30, 54] },
  { version: 12, size: 65, totalCodewords: 466, ecPerBlock: 22, blocks: [{ count: 6, dataCodewords: 36 }, { count: 2, dataCodewords: 37 }], alignmentCenters: [6, 32, 58] },
  { version: 13, size: 69, totalCodewords: 532, ecPerBlock: 22, blocks: [{ count: 8, dataCodewords: 37 }, { count: 1, dataCodewords: 38 }], alignmentCenters: [6, 34, 62] },
  { version: 14, size: 73, totalCodewords: 581, ecPerBlock: 24, blocks: [{ count: 4, dataCodewords: 40 }, { count: 5, dataCodewords: 41 }], alignmentCenters: [6, 26, 46, 66] },
  { version: 15, size: 77, totalCodewords: 655, ecPerBlock: 24, blocks: [{ count: 5, dataCodewords: 41 }, { count: 5, dataCodewords: 42 }], alignmentCenters: [6, 26, 48, 70] },
  { version: 16, size: 81, totalCodewords: 733, ecPerBlock: 28, blocks: [{ count: 7, dataCodewords: 45 }, { count: 3, dataCodewords: 46 }], alignmentCenters: [6, 26, 50, 74] },
];

const GF_EXP = new Uint8Array(512);
const GF_LOG = new Uint8Array(256);
{
  let value = 1;
  for (let i = 0; i < 255; i++) {
    GF_EXP[i] = value;
    GF_LOG[value] = i;
    value <<= 1;
    if (value & 0x100) value ^= 0x11d;
  }
  for (let i = 255; i < 512; i++) GF_EXP[i] = GF_EXP[i - 255];
}

const gfMul = (a: number, b: number): number =>
  a === 0 || b === 0 ? 0 : GF_EXP[GF_LOG[a] + GF_LOG[b]];

const rsGenerator = (degree: number): Uint8Array => {
  let poly = new Uint8Array([1]);
  for (let i = 0; i < degree; i++) {
    const next = new Uint8Array(poly.length + 1);
    const factor = GF_EXP[i];
    for (let j = 0; j < poly.length; j++) {
      next[j] ^= poly[j];
      next[j + 1] ^= gfMul(poly[j], factor);
    }
    poly = next;
  }
  return poly;
};

const rsRemainder = (data: Uint8Array, ecLength: number): Uint8Array => {
  const generator = rsGenerator(ecLength);
  const remainder = new Uint8Array(ecLength);
  for (const byte of data) {
    const factor = byte ^ remainder[0];
    remainder.copyWithin(0, 1);
    remainder[ecLength - 1] = 0;
    if (factor !== 0) {
      for (let i = 0; i < ecLength; i++) remainder[i] ^= gfMul(generator[i + 1], factor);
    }
  }
  return remainder;
};

const dataCapacity = (spec: QrVersionSpec): number =>
  spec.blocks.reduce((sum, group) => sum + group.count * group.dataCodewords, 0);

const encodeDataCodewords = (
  bytes: Uint8Array,
  version: number,
  capacity: number,
): Uint8Array => {
  const bits: number[] = [];
  const pushBits = (value: number, length: number) => {
    for (let i = length - 1; i >= 0; i--) bits.push((value >>> i) & 1);
  };
  pushBits(0b0100, 4);
  pushBits(bytes.length, version >= 10 ? 16 : 8);
  for (const byte of bytes) pushBits(byte, 8);
  const maxBits = capacity * 8;
  const terminator = Math.min(4, maxBits - bits.length);
  for (let i = 0; i < terminator; i++) bits.push(0);
  while (bits.length % 8 !== 0) bits.push(0);
  const output = new Uint8Array(capacity);
  let index = 0;
  for (let i = 0; i < bits.length; i += 8) {
    let value = 0;
    for (let bit = 0; bit < 8; bit++) value = (value << 1) | bits[i + bit];
    output[index++] = value;
  }
  let toggle = true;
  while (index < capacity) {
    output[index++] = toggle ? 0xec : 0x11;
    toggle = !toggle;
  }
  return output;
};

const interleaveCodewords = (data: Uint8Array, spec: QrVersionSpec): Uint8Array => {
  const dataBlocks: Uint8Array[] = [];
  const ecBlocks: Uint8Array[] = [];
  let offset = 0;
  for (const group of spec.blocks) {
    for (let i = 0; i < group.count; i++) {
      const slice = data.subarray(offset, offset + group.dataCodewords);
      offset += group.dataCodewords;
      dataBlocks.push(slice);
      ecBlocks.push(rsRemainder(slice, spec.ecPerBlock));
    }
  }
  const result = new Uint8Array(spec.totalCodewords);
  let position = 0;
  const maxDataLength = Math.max(...dataBlocks.map((block) => block.length));
  for (let i = 0; i < maxDataLength; i++) {
    for (const block of dataBlocks) {
      if (i < block.length) result[position++] = block[i];
    }
  }
  for (let i = 0; i < spec.ecPerBlock; i++) {
    for (const block of ecBlocks) result[position++] = block[i];
  }
  return result;
};

const formatBitsM = (mask: number): number => {
  const data = (0b00 << 3) | (mask & 0b111);
  let remainder = data << 10;
  for (let i = 4; i >= 0; i--) {
    if ((remainder >>> (i + 10)) & 1) remainder ^= 0x537 << i;
  }
  return ((data << 10) | remainder) ^ 0x5412;
};

const versionBits = (version: number): number => {
  let remainder = version << 12;
  for (let i = 5; i >= 0; i--) {
    if ((remainder >>> (i + 12)) & 1) remainder ^= 0x1f25 << i;
  }
  return (version << 12) | remainder;
};

const maskBit = (mask: number, row: number, column: number): boolean => {
  switch (mask) {
    case 0:
      return (row + column) % 2 === 0;
    case 1:
      return row % 2 === 0;
    case 2:
      return column % 3 === 0;
    case 3:
      return (row + column) % 3 === 0;
    case 4:
      return (Math.floor(row / 2) + Math.floor(column / 3)) % 2 === 0;
    case 5:
      return ((row * column) % 2) + ((row * column) % 3) === 0;
    case 6:
      return (((row * column) % 2) + ((row * column) % 3)) % 2 === 0;
    default:
      return (((row + column) % 2) + ((row * column) % 3)) % 2 === 0;
  }
};

const buildBaseMatrix = (spec: QrVersionSpec): { modules: Uint8Array; isFunction: Uint8Array } => {
  const size = spec.size;
  const modules = new Uint8Array(size * size);
  const isFunction = new Uint8Array(size * size);
  const setFunction = (row: number, column: number, dark: boolean) => {
    if (row < 0 || column < 0 || row >= size || column >= size) return;
    const index = row * size + column;
    modules[index] = dark ? 1 : 0;
    isFunction[index] = 1;
  };
  const drawFinder = (top: number, left: number) => {
    for (let rowOffset = -1; rowOffset <= 7; rowOffset++) {
      for (let columnOffset = -1; columnOffset <= 7; columnOffset++) {
        const dark = rowOffset >= 0 && rowOffset <= 6 && columnOffset >= 0 && columnOffset <= 6
          && (
            rowOffset === 0
            || rowOffset === 6
            || columnOffset === 0
            || columnOffset === 6
            || (rowOffset >= 2 && rowOffset <= 4 && columnOffset >= 2 && columnOffset <= 4)
          );
        setFunction(top + rowOffset, left + columnOffset, dark);
      }
    }
  };
  drawFinder(0, 0);
  drawFinder(0, size - 7);
  drawFinder(size - 7, 0);

  for (let i = 8; i < size - 8; i++) {
    setFunction(6, i, i % 2 === 0);
    setFunction(i, 6, i % 2 === 0);
  }

  for (const row of spec.alignmentCenters) {
    for (const column of spec.alignmentCenters) {
      if (isFunction[row * size + column]) continue;
      for (let rowOffset = -2; rowOffset <= 2; rowOffset++) {
        for (let columnOffset = -2; columnOffset <= 2; columnOffset++) {
          const distance = Math.max(Math.abs(rowOffset), Math.abs(columnOffset));
          setFunction(row + rowOffset, column + columnOffset, distance !== 1);
        }
      }
    }
  }

  for (let i = 0; i < 9; i++) {
    if (!isFunction[8 * size + i]) setFunction(8, i, false);
    if (!isFunction[i * size + 8]) setFunction(i, 8, false);
  }
  for (let i = 0; i < 8; i++) {
    setFunction(8, size - 1 - i, false);
    setFunction(size - 1 - i, 8, false);
  }
  setFunction(size - 8, 8, true);

  if (spec.version >= 7) {
    const bits = versionBits(spec.version);
    for (let i = 0; i < 18; i++) {
      const dark = ((bits >>> i) & 1) === 1;
      const first = size - 11 + (i % 3);
      const second = Math.floor(i / 3);
      setFunction(first, second, dark);
      setFunction(second, first, dark);
    }
  }

  return { modules, isFunction };
};

const writeFormat = (modules: Uint8Array, size: number, mask: number): void => {
  const bits = formatBitsM(mask);
  const firstCoordinates: Array<[number, number]> = [
    [8, 0], [8, 1], [8, 2], [8, 3], [8, 4], [8, 5], [8, 7], [8, 8],
    [7, 8], [5, 8], [4, 8], [3, 8], [2, 8], [1, 8], [0, 8],
  ];
  const secondCoordinates: Array<[number, number]> = [
    [size - 1, 8], [size - 2, 8], [size - 3, 8], [size - 4, 8], [size - 5, 8],
    [size - 6, 8], [size - 7, 8], [8, size - 8], [8, size - 7], [8, size - 6],
    [8, size - 5], [8, size - 4], [8, size - 3], [8, size - 2], [8, size - 1],
  ];
  for (let i = 0; i < 15; i++) {
    const dark = ((bits >>> (14 - i)) & 1) === 1 ? 1 : 0;
    const [firstRow, firstColumn] = firstCoordinates[i];
    const [secondRow, secondColumn] = secondCoordinates[i];
    modules[firstRow * size + firstColumn] = dark;
    modules[secondRow * size + secondColumn] = dark;
  }
};

const penaltyScore = (modules: Uint8Array, size: number): number => {
  let score = 0;
  for (let row = 0; row < size; row++) {
    let run = 1;
    for (let column = 1; column < size; column++) {
      if (modules[row * size + column] === modules[row * size + column - 1]) {
        run++;
        if (run === 5) score += 3;
        else if (run > 5) score += 1;
      } else {
        run = 1;
      }
    }
  }
  for (let column = 0; column < size; column++) {
    let run = 1;
    for (let row = 1; row < size; row++) {
      if (modules[row * size + column] === modules[(row - 1) * size + column]) {
        run++;
        if (run === 5) score += 3;
        else if (run > 5) score += 1;
      } else {
        run = 1;
      }
    }
  }
  for (let row = 0; row < size - 1; row++) {
    for (let column = 0; column < size - 1; column++) {
      const value = modules[row * size + column];
      if (
        value === modules[row * size + column + 1]
        && value === modules[(row + 1) * size + column]
        && value === modules[(row + 1) * size + column + 1]
      ) {
        score += 3;
      }
    }
  }
  let darkCount = 0;
  for (let i = 0; i < modules.length; i++) darkCount += modules[i];
  const ratio = Math.abs((darkCount * 100) / (size * size) - 50);
  score += Math.floor(ratio / 5) * 10;
  return score;
};

const encodeQrMatrix = (text: string): { size: number; modules: Uint8Array } | null => {
  const bytes = new TextEncoder().encode(text);
  if (bytes.length === 0 || bytes.length > 450) return null;
  const spec = SPECS_M.find((candidate) => {
    const capacity = dataCapacity(candidate);
    const maxBytes = candidate.version >= 10 ? capacity - 3 : capacity - 2;
    return bytes.length <= maxBytes;
  });
  if (!spec) return null;

  const codewords = interleaveCodewords(
    encodeDataCodewords(bytes, spec.version, dataCapacity(spec)),
    spec,
  );
  const { modules: base, isFunction } = buildBaseMatrix(spec);
  const size = spec.size;

  let bitIndex = 0;
  const totalBits = codewords.length * 8;
  let upward = true;
  for (let right = size - 1; right >= 1; right -= 2) {
    if (right === 6) right = 5;
    for (let step = 0; step < size; step++) {
      const row = upward ? size - 1 - step : step;
      for (let columnOffset = 0; columnOffset < 2; columnOffset++) {
        const column = right - columnOffset;
        if (isFunction[row * size + column]) continue;
        let bit = 0;
        if (bitIndex < totalBits) {
          bit = (codewords[bitIndex >>> 3] >>> (7 - (bitIndex & 7))) & 1;
          bitIndex++;
        }
        base[row * size + column] = bit;
      }
    }
    upward = !upward;
  }

  let bestScore = Number.POSITIVE_INFINITY;
  let bestModules = base;
  for (let mask = 0; mask < 8; mask++) {
    const candidate = new Uint8Array(base);
    for (let row = 0; row < size; row++) {
      for (let column = 0; column < size; column++) {
        if (!isFunction[row * size + column] && maskBit(mask, row, column)) {
          candidate[row * size + column] ^= 1;
        }
      }
    }
    writeFormat(candidate, size, mask);
    const score = penaltyScore(candidate, size);
    if (score < bestScore) {
      bestScore = score;
      bestModules = candidate;
    }
  }
  return { size, modules: bestModules };
};

/**
 * Encode text as a QR code SVG data URL, or `null` when it cannot be encoded
 * (empty input, or more than 450 UTF-8 bytes).
 */
export const encodeQrSvgDataUrl = (text: string): string | null => {
  const encoded = encodeQrMatrix(text);
  if (!encoded) return null;
  const { size, modules } = encoded;
  const quiet = 4;
  const total = size + quiet * 2;
  const pathParts: string[] = [];
  for (let row = 0; row < size; row++) {
    let column = 0;
    while (column < size) {
      if (!modules[row * size + column]) {
        column++;
        continue;
      }
      const start = column;
      while (column < size && modules[row * size + column]) column++;
      pathParts.push(`M${start + quiet} ${row + quiet}h${column - start}v1h-${column - start}z`);
    }
  }
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${total} ${total}" shape-rendering="crispEdges"><rect width="${total}" height="${total}" fill="#fff"/><path d="${pathParts.join('')}" fill="#000"/></svg>`;
  return `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`;
};
