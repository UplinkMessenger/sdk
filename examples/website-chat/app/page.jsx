'use client';

import Script from 'next/script';
import Room from '../Room.jsx';

export default function Page() {
  return (
    <>
      <Script src="https://satellite.im/sdk/uplink-chat-0.1.0-6ea9920f0f6c.js" integrity="sha384-Lv5C9dlB/m/qzWzAL5mV7DNvC/l9AbtV5fP68h1nVUih5QyTKKk7VKEUGgiD8aCz" crossOrigin="anonymous" />
      <Room title="Livestream chat" mode="live" />
    </>
  );
}
