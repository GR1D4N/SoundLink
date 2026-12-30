package server

// Version is the server build identity. The server line is versioned on its
// own (2.0 and up) and is reported by /api/v1/info; release tags (v1.1.x)
// cover the clients, so the two numbers no longer have to match.
const Version = "2.0"
