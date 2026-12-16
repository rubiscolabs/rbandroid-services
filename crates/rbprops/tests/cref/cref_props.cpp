// Host driver: the REAL bionic system property implementation (prop_area.cpp, system_properties.cpp,
// contexts_serialized.cpp, ...), compiled unchanged on glibc with shims.
//   cref_props write DIR SCRIPT   AreaInit (writer) in DIR (which must contain property_info), then
//                                 run SCRIPT lines: "add NAME VALUE" / "update NAME VALUE" (VALUE = rest of line)
//   cref_props dump DIR           Init (reader) on DIR and print every property with serial and read
//                                 through the callback API; then `get` results for the NAMEs on stdin
#include "system_properties/system_properties.h"
#include <stdio.h>
#include <string.h>
#include <fstream>
#include <iostream>
#include <string>
#include <filesystem>

static void print_cb(void*, const char* name, const char* value, uint32_t serial) {
  printf("%s\t%u\t%s\n", name, serial, value);
}
static void foreach_cb(const prop_info* pi, void* sp) {
  reinterpret_cast<SystemProperties*>(sp)->ReadCallback(pi, print_cb, nullptr);
}

int main(int argc, char** argv) {
  static SystemProperties sp;
  if (argc >= 4 && !strcmp(argv[1], "write")) {
    bool x = false;
    if (!sp.AreaInit(argv[2], &x)) { fprintf(stderr, "AreaInit failed\n"); return 1; }
    std::ifstream f(argv[3]); std::string line;
    while (std::getline(f, line)) {
      size_t a = line.find(' '); if (a == line.npos) continue;
      std::string op = line.substr(0, a);
      size_t b = line.find(' ', a + 1);
      std::string name = line.substr(a + 1, b == line.npos ? line.npos : b - a - 1);
      std::string value = b == line.npos ? "" : line.substr(b + 1);
      if (op == "add") { if (sp.Add(name.c_str(), name.size(), value.c_str(), value.size()) != 0) { fprintf(stderr, "add failed %s\n", name.c_str()); return 1; } }
      else if (op == "update") {
        const prop_info* pi = sp.Find(name.c_str());
        if (!pi || sp.Update(const_cast<prop_info*>(pi), value.c_str(), value.size()) != 0) { fprintf(stderr, "update failed %s\n", name.c_str()); return 1; }
      }
    }
    return 0;
  }
  if (argc >= 3 && !strcmp(argv[1], "dump")) {
    // bionic decides serialized-vs-split by access("/dev/__properties__/property_info"), so the
    // directory must be the real one: copy DIR there (as init would have created it), root owned.
    std::filesystem::create_directories("/dev/__properties__");
    for (auto& e : std::filesystem::directory_iterator(argv[2])) {
      auto dst = std::filesystem::path("/dev/__properties__") / e.path().filename();
      std::filesystem::copy_file(e.path(), dst, std::filesystem::copy_options::overwrite_existing);
      chmod(dst.c_str(), 0444);
    }
    if (!sp.Init("/dev/__properties__")) { fprintf(stderr, "Init failed (files must be root owned, not group/other writable)\n"); return 1; }
    printf("AREA_SERIAL\t%u\n", sp.AreaSerial());
    sp.Foreach(foreach_cb, &sp);
    std::string name;
    while (std::getline(std::cin, name)) {
      char buf[PROP_VALUE_MAX]; int n = sp.Get(name.c_str(), buf);
      const prop_info* pi = sp.Find(name.c_str());
      printf("GET\t%s\t%d\t%s\t%s\n", name.c_str(), n, buf, pi ? "found" : "missing");
    }
    return 0;
  }
  fprintf(stderr, "usage\n"); return 2;
}
