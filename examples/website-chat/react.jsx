import React from 'react';
import { createRoot } from 'react-dom/client';
import Room from './Room.jsx';

createRoot(document.getElementById('root')).render(<Room title="Community feed" mode="feed" />);
