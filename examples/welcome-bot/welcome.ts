import { Hub, Keys, Space, SpaceChat } from '@uplinkmessenger/uplink-sdk';

export async function welcome(link: string, url = 'wss://satellite.im/hub') {
  const space = Space.fromLink(link);
  const hub = await Hub.connect(url, Keys.generate(), 'lobby-bot');
  try {
    const since = Date.now();
    const chat = await SpaceChat.open(hub, space, 'Welcome bot');
    const greeted = new Set<string>();
    const report = () => console.warn('Could not send. Check the connection and posting permissions.');
    chat.on(event => {
      if (event.type === 'hello' && !greeted.has(event.person.id)) {
        greeted.add(event.person.id);
        chat.send('Welcome! Type !rules for the group guidelines.').catch(report);
      }
      if (event.type === 'message' && event.message.at >= since && event.message.text === '!rules') {
        chat.send('Be kind. No spam.', {
          replyTo: event.message.id,
          embeds: [{
            kind: 'rules', title: 'Group guidelines',
            description: 'Keep personal information out of the public room.',
            actions: [{ label: 'How public chat works', link: 'https://uplinkmessenger.com/docs/sdk/web/' }],
          }],
        }).catch(report);
      }
    });
    return () => { chat.close(); hub.close(); };
  } catch (error) {
    hub.close();
    throw error;
  }
}
