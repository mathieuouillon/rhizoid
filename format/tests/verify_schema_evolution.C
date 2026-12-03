// Test 3: TStreamerInfo and schema evolution, in two processes.
//
//    root -l -b -q format/tests/verify_schema_evolution.C
//
// A single process cannot load two versions of the same class, so stage A (SchemaEvent v1, writes) and
// stage B (SchemaEvent v2 + #pragma read rules, reads) are separate ACLiC-compiled macros run as child
// processes. The exit status is the number of failed checks.

#include <TString.h>
#include <TSystem.h>
#include <cstdio>

int verify_schema_evolution()
{
   TString dir = gSystem->GetDirName(__FILE__);
   gSystem->mkdir(dir + "/build", true);
   TString fname = dir + "/build/schema_test.root";
   int failures = 0;
   for (const char *stage : {"schema_stage_a", "schema_stage_b"}) {
      TString cmd = TString::Format("root -l -b -q '%s/%s.C+(\"%s\")'", dir.Data(), stage, fname.Data());
      printf("== %s\n", cmd.Data());
      fflush(stdout);
      int status = gSystem->Exec(cmd);
      int code = (status >> 8) & 0xff; // system() wait status -> exit code
      printf("== %s exit status %d\n", stage, code);
      failures += code;
   }
   printf("\n%d failure(s)\n", failures);
   return failures;
}
