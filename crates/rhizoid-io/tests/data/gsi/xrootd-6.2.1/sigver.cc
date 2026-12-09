// Prints kXR_sigver requests made by XRootD 6.2.1's own XrdSecProtect
// (libXrdSecProt through XrdSecGetProtection), for a login whose protocol
// has no key and a server that forces signing: the vectors of
// xrootd_sign.rs's test `sigver_requests_are_xrootds_byte_for_byte`.
//
// XrdSecProtect.hh is not installed: put XRootD 6.2.1's
// src/XrdSec/XrdSecProtect.hh in inc/XrdSec/, then, with Homebrew's
// XRootD 6.2.1 (X=/opt/homebrew/Cellar/xrootd/6.2.1):
//   c++ -std=c++17 -Iinc -I$X/include/xrootd sigver.cc -L$X/lib -lXrdUtils \
//     -Wl,-rpath,$X/lib -o sigver && ./sigver
#include <cstdio>
#include <cstring>
#include <cstdlib>
#include <vector>
#include <arpa/inet.h>
#include "XProtocol/XProtocol.hh"
#include "XrdSec/XrdSecInterface.hh"
#include "XrdSec/XrdSecProtect.hh"

extern int XrdSecGetProtection(XrdSecProtect *&, XrdSecProtocol &, ServerResponseBody_Protocol &, unsigned int);
class NoKey : public XrdSecProtocol {
public:
  NoKey() : XrdSecProtocol("unix") {}
  int Authenticate(XrdSecCredentials*, XrdSecParameters**, XrdOucErrInfo*) { return 0; }
  XrdSecCredentials *getCredentials(XrdSecParameters*, XrdOucErrInfo*) { return 0; }
  void Delete() {}
};

static XrdSecProtect *make(int level, int opts) {
  static NoKey proto;
  std::vector<char> buf(sizeof(ServerResponseBody_Protocol) + 16, 0);
  ServerResponseBody_Protocol *r = (ServerResponseBody_Protocol *)buf.data();
  r->secreq.theTag = 'S'; r->secreq.secopt = opts; r->secreq.seclvl = level; r->secreq.secvsz = 0;
  XrdSecProtect *p = 0;
  int rc = XrdSecGetProtection(p, proto, *r, kXR_ShortProtRespLen + 6);
  if (rc < 0 || !p) { fprintf(stderr, "no protection: %d\n", rc); exit(1); }
  return p;
}

static std::vector<unsigned char> req(unsigned short code, const unsigned char params[16], const char *data, int dlen) {
  std::vector<unsigned char> out(24 + dlen);
  out[0] = 0x12; out[1] = 0x34; out[2] = code >> 8; out[3] = code & 0xff;
  memcpy(&out[4], params, 16);
  unsigned int n = htonl(dlen); memcpy(&out[20], &n, 4);
  if (dlen) memcpy(&out[24], data, dlen);
  return out;
}

static void show(const char *name, XrdSecProtect *p, std::vector<unsigned char> r) {
  ClientRequest *cr = (ClientRequest *)r.data();
  if (!(NEED2SECURE(p)(*cr))) { printf("%s none\n", name); return; }
  SecurityRequest *s = 0;
  int n = p->Secure(s, *cr, 0);
  printf("%s ", name);
  for (int i = 0; i < n; i++) printf("%02x", ((unsigned char *)s)[i]);
  printf("\n");
  free(s);
}

int main() {
  unsigned char open_new[16] = {0}; open_new[3] = 0x02 | 0x20; open_new[2] = 0x01;
  unsigned char none[16] = {0};
  XrdSecProtect *compatible = make(1, kXR_secOFrce);
  show("open_new", compatible, req(3010, open_new, "/f", 2));
  unsigned char open_read[16] = {0}; open_read[2] = 0x04; open_read[3] = 0x10;
  show("open_read", compatible, req(3010, open_read, "/f", 2));
  XrdSecProtect *intense = make(3, kXR_secOFrce);
  show("write1", intense, req(3019, none, "data", 4));
  show("write2", intense, req(3019, none, "data", 4));
  XrdSecProtect *data = make(3, kXR_secOFrce | kXR_secOData);
  show("write_data", data, req(3019, none, "data", 4));
  show("truncate", data, req(3028, none, 0, 0));
  return 0;
}
