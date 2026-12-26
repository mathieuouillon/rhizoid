// Writes `root_layouts.root`: a file that describes classes twice at one
// version, with two layouts, as files written by two builds of the same
// code are (merged, or updated). Two ROOT sessions write it, each with
// its own layout of the classes, the second updating the first's file:
//
// - `Track` has no ClassDef (a "foreign" class): ROOT describes both of
//   its layouts at version 1, and each object written says which by its
//   checksum, after a version 0;
// - `Event`, foreign too, has one layout, and holds a `Track`;
// - `Bag` holds a `std::vector<Track>`, which ROOT streams member-wise;
// - `Hit` derives from `Track`: its checksum is of its base's, so it has
//   two layouts too.
//
// (ROOT keeps one description of a class with a ClassDef per version, so
// it writes no file with two of those.)
//
// Each session writes keys `track<L>`, `event<L>`, `tracks<L>` (a
// `std::vector<Track>`), `bag<L>` and `hit<L>`, and a tree `t<L>` of
// three entries, with `Track` split, kept whole, in a split `Event`, in a
// `std::vector<Track>` split and not, in a `Bag` kept whole and in a split
// `std::vector<Hit>`. `layouts_dump` prints, member by member in their
// order with their types, what ROOT reads of the objects of this
// session's layout; the two
// outputs, one after the other, are `root_layouts.txt`, which
// `tests/layouts.rs` compares rhizoid's reading with. (Without a
// dictionary, ROOT 6.42 reads the objects of the second layout wrongly.)
//
//   for L in 1 2; do root -b -q -l \
//     -e "gSystem->SetBuildDir(\"/tmp/layouts$L\", true)" \
//     -e "gSystem->AddIncludePath(\"-DLAYOUT=$L\")" \
//     -e '.L tests/cross/root_layouts.C++' \
//     -e "layouts_write(\"crates/rhizoid-io/tests/data/root_layouts.root\")"; done
//   for L in 1 2; do root ... the same, with \
//     -e "layouts_dump(\"crates/rhizoid-io/tests/data/root_layouts.root\")"; \
//     done | grep -v '^Info in' > crates/rhizoid-io/tests/data/root_layouts.txt
//
// `root_layout_once.root`, a file that describes each class once, is the
// first session alone (`L=1`, writing to that file). `layouts_dump_keys`
// prints what ROOT reads of the keys `tests/layouts.rs` writes of its
// objects.
//
// `root_layout_third.root` is written as `root_layouts.root` is, by the
// sessions `L=1` and `L=3`: a third layout of the classes, which a file of
// the first two does not describe.

#include <TFile.h>
#include <TKey.h>
#include <TList.h>
#include <TTree.h>

#include <cstdio>
#include <vector>

#ifndef LAYOUT
#define LAYOUT 1
#endif

#if LAYOUT == 1
struct Track {
   int fId = 0;
   float fPt = 0;
};
#elif LAYOUT == 2
struct Track {
   double fPt = 0;
   int fId = 0;
   short fCharge = 0;
};
#else
struct Track {
   short fCharge = 0;
   int fId = 0;
   double fPt = 0;
};
#endif

struct Event {
   int fRun = 0;
   Track fTrack;
};

struct Bag {
   std::vector<Track> fTracks;
};

struct Hit : Track {
   int fLayer = 0;
};

#ifdef __ROOTCLING__
#pragma link C++ class std::vector<Track>+;
#pragma link C++ class std::vector<Hit>+;
#endif

// Values that say which session, entry and item they come from.
void fill(Track &t, int layout, int entry, int item)
{
   t.fId = 100 * layout + 10 * entry + item;
   t.fPt = 0.5 + layout + entry + 0.25 * item;
#if LAYOUT != 1
   t.fCharge = static_cast<short>(entry % 2 == 0 ? 1 : -1);
#endif
}

void layouts_write(const char *path)
{
   const int l = LAYOUT;
   TFile f(path, l == 1 ? "RECREATE" : "UPDATE", "", 0);

   Track track;
   fill(track, l, 7, 0);
   f.WriteObjectAny(&track, "Track", Form("track%d", l));
   Event event;
   event.fRun = l;
   fill(event.fTrack, l, 8, 0);
   f.WriteObjectAny(&event, "Event", Form("event%d", l));
   std::vector<Track> list(2);
   fill(list[0], l, 9, 0);
   fill(list[1], l, 9, 1);
   f.WriteObjectAny(&list, "vector<Track>", Form("tracks%d", l));
   Bag bag;
   bag.fTracks = list;
   fill(bag.fTracks[1], l, 9, 2);
   f.WriteObjectAny(&bag, "Bag", Form("bag%d", l));
   Hit hit;
   fill(hit, l, 9, 3);
   hit.fLayer = l;
   f.WriteObjectAny(&hit, "Hit", Form("hit%d", l));

   TTree t(Form("t%d", l), "two layouts");
   Track split, whole;
   Event ev;
   std::vector<Track> tracks, tracks0;
   Bag inbag;
   std::vector<Hit> hits;
   t.Branch("split", &split, 32000, 99);
   t.Branch("whole", &whole, 32000, 0);
   t.Branch("event", &ev, 32000, 99);
   t.Branch("tracks", &tracks, 32000, 99);
   t.Branch("tracks0", &tracks0, 32000, 0);
   t.Branch("bag", &inbag, 32000, 0);
   t.Branch("hits", &hits, 32000, 99);
   for (int e = 0; e < 3; ++e) {
      fill(split, l, e, 0);
      fill(whole, l, e, 1);
      ev.fRun = 10 * l + e;
      fill(ev.fTrack, l, e, 2);
      tracks.clear();
      hits.clear();
      for (int k = 0; k < e; ++k) {
         tracks.emplace_back();
         fill(tracks.back(), l, e, 3 + k);
         hits.emplace_back();
         fill(hits.back(), l, e, 6 + k);
         hits.back().fLayer = e + k;
      }
      tracks0 = tracks;
      for (auto &t0 : tracks0)
         t0.fId += 50;
      inbag.fTracks = tracks0;
      for (auto &t0 : inbag.fTracks)
         t0.fId += 20;
      t.Fill();
   }
   t.Write();
   f.Close();
}

// A track's members, in their order: `name:type=value`.
void members(const Track &t)
{
#if LAYOUT == 1
   printf(" fId:int=%d fPt:float=%g", t.fId, t.fPt);
#elif LAYOUT == 2
   printf(" fPt:double=%g fId:int=%d fCharge:short=%d", t.fPt, t.fId, t.fCharge);
#else
   printf(" fCharge:short=%d fId:int=%d fPt:double=%g", t.fCharge, t.fId, t.fPt);
#endif
}

void print(const char *what, const Track &t)
{
   printf("%s", what);
   members(t);
   printf("\n");
}

void print(const char *what, const std::vector<Track> &list)
{
   for (size_t k = 0; k < list.size(); ++k)
      print(Form("%s[%zu]", what, k), list[k]);
}

void print(const char *what, const Hit &h)
{
   printf("%s", what);
   members(h);
   printf(" fLayer:int=%d\n", h.fLayer);
}

void layouts_dump(const char *path)
{
   TFile f(path);
   {
      const int l = LAYOUT;
      auto *track = static_cast<Track *>(f.GetKey(Form("track%d", l))->ReadObjectAny(TClass::GetClass("Track")));
      print(Form("track%d", l), *track);
      auto *event = static_cast<Event *>(f.GetKey(Form("event%d", l))->ReadObjectAny(TClass::GetClass("Event")));
      printf("event%d fRun:int=%d\n", l, event->fRun);
      print(Form("event%d.fTrack", l), event->fTrack);
      auto *list = static_cast<std::vector<Track> *>(
         f.GetKey(Form("tracks%d", l))->ReadObjectAny(TClass::GetClass("vector<Track>")));
      print(Form("tracks%d", l), *list);
      auto *bag = static_cast<Bag *>(f.GetKey(Form("bag%d", l))->ReadObjectAny(TClass::GetClass("Bag")));
      print(Form("bag%d.fTracks", l), bag->fTracks);
      auto *hit = static_cast<Hit *>(f.GetKey(Form("hit%d", l))->ReadObjectAny(TClass::GetClass("Hit")));
      print(Form("hit%d", l), *hit);
      auto *t = f.Get<TTree>(Form("t%d", l));
      Track *split = nullptr, *whole = nullptr;
      Event *ev = nullptr;
      std::vector<Track> *tracks = nullptr, *tracks0 = nullptr;
      Bag *inbag = nullptr;
      std::vector<Hit> *hits = nullptr;
      t->SetBranchAddress("split", &split);
      t->SetBranchAddress("whole", &whole);
      t->SetBranchAddress("event", &ev);
      t->SetBranchAddress("tracks", &tracks);
      t->SetBranchAddress("tracks0", &tracks0);
      t->SetBranchAddress("bag", &inbag);
      t->SetBranchAddress("hits", &hits);
      for (Long64_t e = 0; e < t->GetEntries(); ++e) {
         t->GetEntry(e);
         print(Form("t%d[%lld].split", l, e), *split);
         print(Form("t%d[%lld].whole", l, e), *whole);
         printf("t%d[%lld].event fRun:int=%d\n", l, e, ev->fRun);
         print(Form("t%d[%lld].event.fTrack", l, e), ev->fTrack);
         print(Form("t%d[%lld].tracks", l, e), *tracks);
         print(Form("t%d[%lld].tracks0", l, e), *tracks0);
         print(Form("t%d[%lld].bag.fTracks", l, e), inbag->fTracks);
         for (size_t k = 0; k < hits->size(); ++k)
            print(Form("t%d[%lld].hits[%zu]", l, e, k), (*hits)[k]);
      }
      t->ResetBranchAddresses();
   }
}

// What ROOT reads, with the dictionary of this session's layout, of every
// key of a file of objects of one layout (`tests/layouts.rs` writes them),
// as `layouts_dump` prints them: by the key's name, a `Bag` by its
// tracks, an `Event` by its run and track.
void layouts_dump_keys(const char *path)
{
   TFile f(path);
   TIter next(f.GetListOfKeys());
   while (TKey *key = static_cast<TKey *>(next())) {
      const TString cls = key->GetClassName();
      const char *name = key->GetName();
      void *object = key->ReadObjectAny(TClass::GetClass(cls));
      if (object == nullptr) {
         printf("%s unread\n", name);
      } else if (cls == "Track") {
         print(name, *static_cast<Track *>(object));
      } else if (cls == "Hit") {
         print(name, *static_cast<Hit *>(object));
      } else if (cls == "Event") {
         const Event *event = static_cast<Event *>(object);
         printf("%s fRun:int=%d\n", name, event->fRun);
         print(Form("%s.fTrack", name), event->fTrack);
      } else if (cls == "Bag") {
         print(Form("%s.fTracks", name), static_cast<Bag *>(object)->fTracks);
      } else {
         printf("%s of class %s\n", name, cls.Data());
      }
   }
}
