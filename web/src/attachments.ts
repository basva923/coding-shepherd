// Pictures that go with a message: a screenshot pasted into the message
// box, dropped on it, or picked from a file.
//
// A picture is sent as it is when it is one of the kinds an agent takes and
// small enough. Anything else the browser can draw — a screenshot of a large
// screen, a photo from a phone, a BMP from an old clipboard — is drawn again
// here, smaller if it has to be, and sent as that: being told "too large"
// about a screenshot one has just taken is no help to anyone.

/** What the server takes (see `shepherd_protocol::image`). */
export const PICTURE_TYPES = ['image/png', 'image/jpeg', 'image/gif', 'image/webp'];
export const MAX_PICTURE_BYTES = 8 * 1024 * 1024;
export const MAX_PICTURES = 8;
/** A picture that has to be drawn again gets at most this many pixels on its longest side. */
const MAX_SIDE = 4096;

/** A picture waiting in a message box. */
export interface Attachment {
  key: number;
  blob: Blob;
  /** For showing it while it waits. */
  url: string;
  name: string;
}

let keys = 0;

const encode = (canvas: HTMLCanvasElement, type: string, quality?: number) => new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, type, quality));

/** `blob` as a picture that can be sent, or the reason it cannot be. */
async function sendable(blob: Blob): Promise<Blob> {
  if (PICTURE_TYPES.includes(blob.type) && blob.size <= MAX_PICTURE_BYTES) return blob;
  let bitmap: ImageBitmap;
  try {
    bitmap = await createImageBitmap(blob);
  } catch {
    throw new Error('This is not a picture the browser can read.');
  }
  const scale = Math.min(1, MAX_SIDE / Math.max(bitmap.width, bitmap.height));
  const canvas = document.createElement('canvas');
  canvas.width = Math.max(1, Math.round(bitmap.width * scale));
  canvas.height = Math.max(1, Math.round(bitmap.height * scale));
  canvas.getContext('2d')?.drawImage(bitmap, 0, 0, canvas.width, canvas.height);
  bitmap.close();
  // Sharp first; a photograph that is still too large loses a little instead.
  for (const [type, quality] of [['image/png'], ['image/jpeg', 0.9], ['image/jpeg', 0.75]] as [string, number?][]) {
    const drawn = await encode(canvas, type, quality);
    if (drawn && drawn.size <= MAX_PICTURE_BYTES) return drawn;
  }
  throw new Error('This picture is too large to send.');
}

/** Make an attachment of a pasted, dropped or chosen file. */
export async function attach(file: Blob, name = ''): Promise<Attachment> {
  const blob = await sendable(file);
  return { key: ++keys, blob, url: URL.createObjectURL(blob), name: name || (file instanceof File ? file.name : '') || 'picture' };
}

export function release(attachments: Attachment[]) {
  for (const attachment of attachments) URL.revokeObjectURL(attachment.url);
}

/** The pictures among what was pasted or dropped. */
export function pictureFiles(data: DataTransfer | null): File[] {
  return [...(data?.files ?? [])].filter((file) => file.type.startsWith('image/'));
}
