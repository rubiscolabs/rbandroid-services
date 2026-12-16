// Host driver: the REAL AOSP property_info parser/serializer.
//   cref_pi build  CONTEXTS_FILE OUT      parse the file (require_prefix_or_exact) and write the trie
//   cref_pi lookup PROPERTY_INFO NAME...  print "name context type" using the real parser
#include <property_info_parser/property_info_parser.h>
#include <property_info_serializer/property_info_serializer.h>
#include <stdio.h>
#include <string.h>
#include <fstream>
#include <sstream>
using namespace android::properties;
int main(int argc, char** argv) {
  if (argc >= 4 && !strcmp(argv[1], "build")) {
    std::ifstream f(argv[2]); std::stringstream ss; ss << f.rdbuf();
    std::vector<PropertyInfoEntry> entries; std::vector<std::string> errors;
    ParsePropertyInfoFile(ss.str(), true, &entries, &errors);
    for (auto& e : errors) fprintf(stderr, "parse error: %s\n", e.c_str());
    std::string out, err;
    if (!BuildTrie(entries, "u:object_r:default_prop:s0", "string", &out, &err)) { fprintf(stderr, "%s\n", err.c_str()); return 1; }
    std::ofstream o(argv[3], std::ios::binary); o.write(out.data(), out.size());
    printf("%zu entries, %zu bytes\n", entries.size(), out.size());
    return 0;
  }
  if (argc >= 4 && !strcmp(argv[1], "lookup")) {
    PropertyInfoAreaFile file;
    if (!file.LoadPath(argv[2])) { fprintf(stderr, "cannot load %s\n", argv[2]); return 1; }
    for (int i = 3; i < argc; i++) {
      const char *c = nullptr, *t = nullptr;
      file->GetPropertyInfo(argv[i], &c, &t);
      printf("%s %s %s\n", argv[i], c ? c : "(null)", t ? t : "(null)");
    }
    return 0;
  }
  fprintf(stderr, "usage\n"); return 2;
}
