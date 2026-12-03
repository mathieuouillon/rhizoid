// Writes, with ROOT itself, an object of a class with a schema rule: ROOT
// embeds the rule in the file's class descriptions (`listOfRules`). The
// fixture of `schema_rules_are_read` in `tests/classes.rs`.
//
//   root -b -q -l 'tests/cross/root_rules.C+("root_rules.root")'

#include <TFile.h>
#include <TObject.h>

class Ruled : public TObject {
public:
   Float_t fX = 0;
   ClassDef(Ruled, 2)
};

#ifdef __ROOTCLING__
#pragma read sourceClass="Ruled" version="[1]" source="float fY" targetClass="Ruled" target="fX" code="{ fX = 2 * onfile.fY; }"
#endif

void root_rules(const char *path)
{
   TFile f(path, "RECREATE", "", 0);
   Ruled r;
   r.fX = 1.5;
   r.Write("ruled");
}
