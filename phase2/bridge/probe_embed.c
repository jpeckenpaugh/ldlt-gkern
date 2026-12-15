/*
 * Minimal embedded-CPython probe for phase2/bridge/EVAL.md.
 *
 * Loads libpython3.15.dylib with dlopen and calls the raw C API (no PyO3,
 * no compile-time libpython link) to measure Py_InitializeEx, importing the
 * real grounded_kernel.plugins.gitops module, and calling manifest().
 * Exploratory only; not part of the shipped bridge.
 */
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <sys/resource.h>

typedef void (*Py_InitializeEx_t)(int);
typedef int (*Py_FinalizeEx_t)(void);
typedef void *(*PyImport_ImportModule_t)(const char *);
typedef void *(*PyObject_GetAttrString_t)(void *, const char *);
typedef void *(*PyObject_CallObject_t)(void *, void *);
typedef void *(*PyObject_Repr_t)(void *);
typedef const char *(*PyUnicode_AsUTF8_t)(void *);
typedef void (*Py_DecRef_t)(void *);
typedef void *(*PyErr_Occurred_t)(void);
typedef void (*PyErr_Print_t)(void);
typedef void (*PyErr_Clear_t)(void);
typedef int (*PyRun_SimpleString_t)(const char *);
typedef int (*Py_IsInitialized_t)(void);

static double now_ms(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return ts.tv_sec * 1000.0 + ts.tv_nsec / 1e6;
}

#define LOAD(lib, var, type, sym)                       \
    do {                                                \
        *(void **)(&var) = dlsym((lib), (sym));         \
        if (!(var)) {                                   \
            fprintf(stderr, "dlsym failed: %s\n", sym); \
            return 2;                                   \
        }                                               \
    } while (0)

int main(int argc, char **argv) {
    if (argc < 2) {
        fprintf(stderr, "usage: probe_embed <libpython.dylib> [src_path]\n");
        return 2;
    }
    const char *libpath = argv[1];
    const char *srcpath = argc >= 3 ? argv[2] : NULL;

    void *lib = dlopen(libpath, RTLD_NOW | RTLD_GLOBAL);
    if (!lib) {
        fprintf(stderr, "dlopen failed: %s\n", dlerror());
        return 3;
    }

    Py_InitializeEx_t Py_InitializeEx;
    Py_FinalizeEx_t Py_FinalizeEx;
    PyImport_ImportModule_t PyImport_ImportModule;
    PyObject_GetAttrString_t PyObject_GetAttrString;
    PyObject_CallObject_t PyObject_CallObject;
    PyObject_Repr_t PyObject_Repr;
    PyUnicode_AsUTF8_t PyUnicode_AsUTF8;
    Py_DecRef_t Py_DecRef;
    PyErr_Occurred_t PyErr_Occurred;
    PyErr_Print_t PyErr_Print;
    PyErr_Clear_t PyErr_Clear;
    PyRun_SimpleString_t PyRun_SimpleString;
    Py_IsInitialized_t Py_IsInitialized;

    LOAD(lib, Py_InitializeEx, Py_InitializeEx_t, "Py_InitializeEx");
    LOAD(lib, Py_FinalizeEx, Py_FinalizeEx_t, "Py_FinalizeEx");
    LOAD(lib, PyImport_ImportModule, PyImport_ImportModule_t, "PyImport_ImportModule");
    LOAD(lib, PyObject_GetAttrString, PyObject_GetAttrString_t, "PyObject_GetAttrString");
    LOAD(lib, PyObject_CallObject, PyObject_CallObject_t, "PyObject_CallObject");
    LOAD(lib, PyObject_Repr, PyObject_Repr_t, "PyObject_Repr");
    LOAD(lib, PyUnicode_AsUTF8, PyUnicode_AsUTF8_t, "PyUnicode_AsUTF8");
    LOAD(lib, Py_DecRef, Py_DecRef_t, "Py_DecRef");
    LOAD(lib, PyErr_Occurred, PyErr_Occurred_t, "PyErr_Occurred");
    LOAD(lib, PyErr_Print, PyErr_Print_t, "PyErr_Print");
    LOAD(lib, PyErr_Clear, PyErr_Clear_t, "PyErr_Clear");
    LOAD(lib, PyRun_SimpleString, PyRun_SimpleString_t, "PyRun_SimpleString");
    LOAD(lib, Py_IsInitialized, Py_IsInitialized_t, "Py_IsInitialized");

    double t0 = now_ms();
    Py_InitializeEx(0);
    double t1 = now_ms();
    if (!Py_IsInitialized()) {
        fprintf(stderr, "Py_InitializeEx did not initialize\n");
        return 4;
    }

    if (srcpath && srcpath[0]) {
        /* Path is controlled by the probe invocation; avoid quoting surprises. */
        if (strchr(srcpath, '\'') != NULL) {
            fprintf(stderr, "src path contains quote\n");
            return 2;
        }
        char stmt[4600];
        snprintf(stmt, sizeof(stmt),
                 "import sys\np = r'%s'\nif p not in sys.path: sys.path.insert(0, p)\n",
                 srcpath);
        if (PyRun_SimpleString(stmt) != 0) {
            PyErr_Print();
            fprintf(stderr, "sys.path setup failed\n");
            return 5;
        }
    }

    double t2 = now_ms();
    void *mod = PyImport_ImportModule("grounded_kernel.plugins.gitops");
    double t3 = now_ms();
    if (!mod) {
        PyErr_Print();
        fprintf(stderr, "import failed\n");
        return 6;
    }
    void *manifest_fn = PyObject_GetAttrString(mod, "manifest");
    if (!manifest_fn) {
        PyErr_Print();
        fprintf(stderr, "getattr manifest failed\n");
        return 7;
    }
    double t4 = now_ms();
    void *result = PyObject_CallObject(manifest_fn, NULL);
    double t5 = now_ms();
    if (!result) {
        PyErr_Print();
        fprintf(stderr, "manifest() raised\n");
        return 8;
    }
    void *repr = PyObject_Repr(result);
    const char *text = repr ? PyUnicode_AsUTF8(repr) : "<repr failed>";
    printf("manifest=%s\n", text ? text : "<null>");
    if (repr) Py_DecRef(repr);
    Py_DecRef(result);

    /* Exception-state probe: raise, clear, then call manifest() again. */
    int raised = PyRun_SimpleString("raise RuntimeError('probe-boom')");
    int had_error = PyErr_Occurred() != NULL;
    if (had_error) PyErr_Clear();
    void *result2 = PyObject_CallObject(manifest_fn, NULL);
    int usable_after = result2 != NULL;
    if (result2) Py_DecRef(result2); else PyErr_Print();
    Py_DecRef(manifest_fn);
    Py_DecRef(mod);

    double t6 = now_ms();
    int finalize_rc = Py_FinalizeEx();
    double t7 = now_ms();

    struct rusage ru;
    getrusage(RUSAGE_SELF, &ru);

    printf("init_ms=%.3f\n", t1 - t0);
    printf("path_setup_ms=%.3f\n", t2 - t1);
    printf("import_gitops_ms=%.3f\n", t3 - t2);
    printf("get_manifest_attr_ms=%.3f\n", t4 - t3);
    printf("invoke_manifest_ms=%.3f\n", t5 - t4);
    printf("finalize_ms=%.3f\n", t7 - t6);
    printf("total_ms=%.3f\n", t7 - t0);
    printf("raise_return=%d had_error=%d usable_after_clear=%d\n",
           raised, had_error, usable_after);
    printf("finalize_rc=%d\n", finalize_rc);
    printf("maxrss_kb=%ld\n", ru.ru_maxrss);
    fflush(stdout);
    return 0;
}
