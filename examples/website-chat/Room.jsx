import React, { useState } from 'react';

export default function Room({ title, mode }) {
  const [space, setSpace] = useState('');
  return (
    <main style={{ maxWidth: '42rem', margin: '2rem auto', font: '1rem system-ui' }}>
      <h1>{title}</h1>
      <p><a href="https://satellite.im/app/admin/">Create a room</a> and share only its public link.
        Anyone with the link can read messages. Keep the owner key private.</p>
      <form onSubmit={event => {
        event.preventDefault();
        setSpace(event.currentTarget.querySelector('input').value.trim());
      }}>
        <label>Public space link <input type="url" required placeholder="https://satellite.im/join/#…"
          pattern="https://(satellite\.im|uplinkmessenger\.com)/join/#.+" /></label>
        <button>Open chat</button>
      </form>
      {space && <uplink-chat space={space} mode={mode} theme="auto" />}
    </main>
  );
}
