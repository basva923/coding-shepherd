// A command to copy: shown whole, with a button that copies it.

import { useState } from 'react';
import { copyText } from '../lib';
import { notify } from '../store';
import { IconButton } from '../ui';

export function Copyable({ text, label }: { text: string; label: string }) {
  const [copied, setCopied] = useState(false);
  return (
    <div className="command">
      <pre>{text}</pre>
      <IconButton
        icon={copied ? 'check' : 'copy'}
        label={`Copy ${label}`}
        onClick={async () => {
          if (await copyText(text)) {
            setCopied(true);
            setTimeout(() => setCopied(false), 1500);
          } else {
            notify('warn', 'Copy failed — select the text and copy it by hand.');
          }
        }}
      />
    </div>
  );
}
