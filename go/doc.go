// Package uplink is Uplink for Go: spaces, their chat and roles, sealed end to end.
//
// It is held byte for byte to the Uplink app and the Rust core by the repository's shared test vectors
// (vectors/core.json): the same keys, names, links, rooms, sealed packets and signatures, so a space made here opens in
// the app and the other way round.
//
// A global chat for a platform:
//
//	keys, _ := uplink.KeysFromHex(os.Getenv("PLATFORM_KEY")) // or uplink.GenerateKeys(), then keep keys.ScalarHex()
//	space := uplink.CreateSpace("Lobby", keys)               // you own it: your signed roster decides who may write
//	hub, err := uplink.Connect(ctx, "wss://satellite.im/hub", keys, "bot")
//	if err != nil { … }
//	chat, err := uplink.OpenChat(ctx, hub, space, "Lobby bot")
//	if err != nil { … }
//	chat.On(func(e uplink.ChatEvent) {
//		if m, ok := e.(uplink.MessageEvent); ok {
//			fmt.Println(m.Message.Name+":", m.Message.Text)
//		}
//	})
//	chat.Send("Welcome!")
//	fmt.Println(space.Link()) // anyone opens this in the app or a browser to join
//
// Moderation is enforced by every device from the owner's signed roster: [SpaceChat.SetRole], [SpaceChat.Ban],
// [SpaceChat.Kick], [SpaceChat.GrantAdmin]; and by signed packets beside it ([SpaceChat.Hide], [SpaceChat.Timeout],
// [SpaceChat.BanMember], [SpaceChat.Report]).
//
// Listeners given to On are called on the goroutine that hears the relay, in turn: they must not block. To wait for
// something, start waiting with Expect before doing what makes it happen.
package uplink
