/*
 * Penumbra native runtime: COM projection layer (abi "com").
 *
 * The reference interpreter implements the `com` projection in its host layer;
 * the native backend needs the same surface in C so `--backend native` keeps
 * working without the VM. Everything here is real COM:
 *
 *   CoInitializeEx / CoUninitialize      process COM state
 *   CoCreateInstance(CLSID_Demo)          in-process demo IDispatch object
 *   CoCreateInstanceFromProgID(WStr)      CLSIDFromProgID + IDispatch
 *   QueryInterface(obj, iid)              IUnknown::QueryInterface
 *   RefCount(obj)                         AddRef + Release, net count
 *   Invoke / Invoke4 / InvokeWStr / InvokeBool   IDispatch::Invoke with VARIANT
 *
 * CLSID_Demo is the same compile-time demo class the interpreter registers, so
 * a native program and an interpreted program see the same behaviour.
 *
 * Handles are raw interface pointers (Retained<Unknown>); references are not
 * released at scope exit because the native backend has no implicit drop, which
 * matches how the rest of this runtime treats owned values (process lifetime).
 *
 * ASCII only: MSVC parses this file with the OEM code page (936).
 */
#define _CRT_SECURE_NO_WARNINGS 1
#define WIN32_LEAN_AND_MEAN 1
#include <windows.h>
#include <objbase.h>
#include <oleauto.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <wchar.h>

#pragma comment(lib, "ole32.lib")
#pragma comment(lib, "oleaut32.lib")

typedef int32_t pnb_i32;
typedef int64_t pnb_i64;

static const GUID PNB_CLSID_DEMO = {
    0x504E4243, 0x0001, 0x0000, {0x50, 0x45, 0x4E, 0x55, 0x4D, 0x42, 0x52, 0x41}};
static const GUID PNB_IID_UNKNOWN = {
    0x00000000, 0x0000, 0x0000, {0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46}};
static const GUID PNB_IID_IDISPATCH = {
    0x00020400, 0x0000, 0x0000, {0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46}};
static const GUID PNB_IID_ICLASSFACTORY = {
    0x00000001, 0x0000, 0x0000, {0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46}};
static const GUID PNB_IID_NULL = {0, 0, 0, {0, 0, 0, 0, 0, 0, 0, 0}};

typedef struct PnbDemoObject {
    IDispatchVtbl *vtbl;
    ULONG refs;
} PnbDemoObject;

typedef struct PnbClassFactory {
    IClassFactoryVtbl *vtbl;
    ULONG refs;
} PnbClassFactory;

static HRESULT pnb_demo_query_interface(IDispatch *this_ptr, const GUID *iid, void **out);
static ULONG pnb_demo_add_ref(IDispatch *this_ptr);
static ULONG pnb_demo_release(IDispatch *this_ptr);
static HRESULT pnb_demo_get_type_info_count(IDispatch *this_ptr, UINT *out);
static HRESULT pnb_demo_get_type_info(IDispatch *this_ptr, UINT ti, LCID lcid, ITypeInfo **out);
static HRESULT pnb_demo_get_ids_of_names(IDispatch *this_ptr, const GUID *riid,
                                        LPOLESTR *names, UINT count, LCID lcid,
                                        DISPID *dispids);
static HRESULT pnb_demo_invoke(IDispatch *this_ptr, DISPID dispid, const GUID *riid,
                              LCID lcid, WORD flags, DISPPARAMS *params, VARIANT *result,
                              EXCEPINFO *excep, UINT *arg_err);

static IDispatchVtbl g_demo_vtbl = {
    (HRESULT(STDMETHODCALLTYPE *)(IDispatch *, const GUID *, void **))pnb_demo_query_interface,
    (ULONG(STDMETHODCALLTYPE *)(IDispatch *))pnb_demo_add_ref,
    (ULONG(STDMETHODCALLTYPE *)(IDispatch *))pnb_demo_release,
    (HRESULT(STDMETHODCALLTYPE *)(IDispatch *, UINT *))pnb_demo_get_type_info_count,
    (HRESULT(STDMETHODCALLTYPE *)(IDispatch *, UINT, LCID, ITypeInfo **))pnb_demo_get_type_info,
    (HRESULT(STDMETHODCALLTYPE *)(IDispatch *, const GUID *, LPOLESTR *, UINT, LCID, DISPID *))
        pnb_demo_get_ids_of_names,
    (HRESULT(STDMETHODCALLTYPE *)(IDispatch *, DISPID, const GUID *, LCID, WORD, DISPPARAMS *,
                                  VARIANT *, EXCEPINFO *, UINT *))pnb_demo_invoke,
};

static HRESULT pnb_factory_query_interface(IClassFactory *this_ptr, const GUID *iid, void **out);
static ULONG pnb_factory_add_ref(IClassFactory *this_ptr);
static ULONG pnb_factory_release(IClassFactory *this_ptr);
static HRESULT pnb_factory_create_instance(IClassFactory *this_ptr, IUnknown *outer,
                                           const GUID *iid, void **out);
static HRESULT pnb_factory_lock_server(IClassFactory *this_ptr, BOOL lock);

static IClassFactoryVtbl g_factory_vtbl = {
    (HRESULT(STDMETHODCALLTYPE *)(IClassFactory *, const GUID *, void **))
        pnb_factory_query_interface,
    (ULONG(STDMETHODCALLTYPE *)(IClassFactory *))pnb_factory_add_ref,
    (ULONG(STDMETHODCALLTYPE *)(IClassFactory *))pnb_factory_release,
    (HRESULT(STDMETHODCALLTYPE *)(IClassFactory *, IUnknown *, const GUID *, void **))
        pnb_factory_create_instance,
    (HRESULT(STDMETHODCALLTYPE *)(IClassFactory *, BOOL))pnb_factory_lock_server,
};

static PnbClassFactory g_factory = {&g_factory_vtbl, 1};
static int g_com_initialized = 0;
static DWORD g_com_cookie = 0;
static int g_com_registered = 0;

static int pnb_guid_is(const GUID *got, const GUID *want) {
    return memcmp(got, want, sizeof(GUID)) == 0;
}

/* -- demo IDispatch object ----------------------------------------------- */

static PnbDemoObject *pnb_demo_new(void) {
    PnbDemoObject *o = (PnbDemoObject *)malloc(sizeof(PnbDemoObject));
    if (o == NULL) {
        return NULL;
    }
    o->vtbl = &g_demo_vtbl;
    o->refs = 1;
    return o;
}

static HRESULT pnb_demo_query_interface(IDispatch *this_ptr, const GUID *iid, void **out) {
    if (out == NULL) {
        return E_POINTER;
    }
    if (iid != NULL && (pnb_guid_is(iid, &PNB_IID_UNKNOWN) || pnb_guid_is(iid, &PNB_IID_IDISPATCH))) {
        *out = this_ptr;
        pnb_demo_add_ref(this_ptr);
        return S_OK;
    }
    *out = NULL;
    return E_NOINTERFACE;
}

static ULONG pnb_demo_add_ref(IDispatch *this_ptr) {
    PnbDemoObject *o = (PnbDemoObject *)this_ptr;
    return ++o->refs;
}

static ULONG pnb_demo_release(IDispatch *this_ptr) {
    PnbDemoObject *o = (PnbDemoObject *)this_ptr;
    if (o->refs > 0) {
        o->refs -= 1;
    }
    if (o->refs == 0) {
        free(o);
        return 0;
    }
    return o->refs;
}

static HRESULT pnb_demo_get_type_info_count(IDispatch *this_ptr, UINT *out) {
    (void)this_ptr;
    if (out != NULL) {
        *out = 0;
    }
    return S_OK;
}

static HRESULT pnb_demo_get_type_info(IDispatch *this_ptr, UINT ti, LCID lcid, ITypeInfo **out) {
    (void)this_ptr;
    (void)ti;
    (void)lcid;
    if (out != NULL) {
        *out = NULL;
    }
    return E_NOTIMPL;
}

static HRESULT pnb_demo_get_ids_of_names(IDispatch *this_ptr, const GUID *riid,
                                        LPOLESTR *names, UINT count, LCID lcid,
                                        DISPID *dispids) {
    (void)this_ptr;
    (void)riid;
    (void)names;
    (void)count;
    (void)lcid;
    (void)dispids;
    return E_NOTIMPL;
}

/* Slot 3 is the demo member: BSTR echoes, BOOL counts, integers sum (a single
 * integer is doubled), exactly like the interpreter's demo object. */
static HRESULT pnb_demo_invoke(IDispatch *this_ptr, DISPID dispid, const GUID *riid,
                              LCID lcid, WORD flags, DISPPARAMS *params, VARIANT *result,
                              EXCEPINFO *excep, UINT *arg_err) {
    UINT i;
    VARIANT *first;
    (void)this_ptr;
    (void)riid;
    (void)lcid;
    (void)flags;
    (void)excep;
    (void)arg_err;
    if (params == NULL || params->rgvarg == NULL || params->cArgs == 0) {
        return DISP_E_BADPARAMCOUNT;
    }
    if (dispid != 3) {
        return DISP_E_MEMBERNOTFOUND;
    }
    first = &params->rgvarg[0];
    if (first->vt == VT_BSTR) {
        BSTR copy;
        if (result == NULL) {
            return S_OK;
        }
        copy = SysAllocString(first->bstrVal);
        if (copy == NULL) {
            return E_OUTOFMEMORY;
        }
        VariantInit(result);
        result->vt = VT_BSTR;
        result->bstrVal = copy;
        return S_OK;
    }
    if (first->vt == VT_BOOL) {
        ULONGLONG truthy = 0;
        for (i = 0; i < params->cArgs; i++) {
            if (params->rgvarg[i].vt == VT_BOOL && params->rgvarg[i].boolVal != 0) {
                truthy += 1;
            }
        }
        if (result != NULL) {
            VariantInit(result);
            result->vt = VT_BOOL;
            result->boolVal = (VARIANT_BOOL)(truthy != 0 ? -1 : 0);
        }
        return S_OK;
    }
    {
        LONGLONG sum = 0;
        for (i = 0; i < params->cArgs; i++) {
            if (params->rgvarg[i].vt == VT_I4) {
                sum += (LONGLONG)(ULONG)params->rgvarg[i].lVal;
            }
        }
        if (params->cArgs == 1) {
            sum *= 2;
        }
        if (result != NULL) {
            VariantInit(result);
            result->vt = VT_I4;
            result->lVal = (LONG)(ULONG)sum;
        }
    }
    return S_OK;
}

/* -- class factory ------------------------------------------------------- */

static HRESULT pnb_factory_query_interface(IClassFactory *this_ptr, const GUID *iid, void **out) {
    if (out == NULL) {
        return E_POINTER;
    }
    if (iid != NULL
        && (pnb_guid_is(iid, &PNB_IID_UNKNOWN) || pnb_guid_is(iid, &PNB_IID_ICLASSFACTORY))) {
        *out = this_ptr;
        pnb_factory_add_ref(this_ptr);
        return S_OK;
    }
    *out = NULL;
    return E_NOINTERFACE;
}

static ULONG pnb_factory_add_ref(IClassFactory *this_ptr) {
    PnbClassFactory *f = (PnbClassFactory *)this_ptr;
    return ++f->refs;
}

static ULONG pnb_factory_release(IClassFactory *this_ptr) {
    PnbClassFactory *f = (PnbClassFactory *)this_ptr;
    if (f->refs > 0) {
        f->refs -= 1;
    }
    return f->refs;
}

static HRESULT pnb_factory_create_instance(IClassFactory *this_ptr, IUnknown *outer,
                                           const GUID *iid, void **out) {
    PnbDemoObject *o;
    HRESULT hr;
    (void)this_ptr;
    if (outer != NULL) {
        return CLASS_E_NOAGGREGATION;
    }
    o = pnb_demo_new();
    if (o == NULL) {
        return E_OUTOFMEMORY;
    }
    hr = pnb_demo_query_interface((IDispatch *)o, iid, out);
    /* Drop the creating reference, exactly like the interpreter's factory: the
     * caller only holds the QueryInterface result. */
    pnb_demo_release((IDispatch *)o);
    return hr;
}

static HRESULT pnb_factory_lock_server(IClassFactory *this_ptr, BOOL lock) {
    (void)this_ptr;
    (void)lock;
    return S_OK;
}

/* -- projection surface -------------------------------------------------- */

static void pnb_com_ensure_init(void) {
    if (!g_com_initialized) {
        CoInitializeEx(NULL, COINIT_APARTMENTTHREADED);
        g_com_initialized = 1;
    }
}

static void pnb_com_ensure_factory(void) {
    if (g_com_registered) {
        return;
    }
    pnb_com_ensure_init();
    if (SUCCEEDED(CoRegisterClassObject(&PNB_CLSID_DEMO, (IUnknown *)&g_factory, CLSCTX_INPROC_SERVER,
                                        REGCLS_MULTIPLEUSE, &g_com_cookie))) {
        g_com_registered = 1;
    }
}

static const GUID *pnb_com_iid_from(pnb_i64 iid) {
    if (iid == 2) {
        return &PNB_IID_UNKNOWN;
    }
    if (iid == 3) {
        return &PNB_IID_IDISPATCH;
    }
    return &PNB_IID_IDISPATCH;
}

/* Returns S_OK or an HRESULT. */
pnb_i64 pnb_com_initialize(void) {
    HRESULT hr;
    pnb_com_ensure_init();
    hr = S_OK;
    return (pnb_i64)hr;
}

pnb_i64 pnb_com_uninitialize(void) {
    if (g_com_registered) {
        CoRevokeClassObject(g_com_cookie);
        g_com_registered = 0;
        g_com_cookie = 0;
    }
    if (g_com_initialized) {
        CoUninitialize();
        g_com_initialized = 0;
    }
    return 0;
}

pnb_i64 pnb_com_create(pnb_i64 clsid, pnb_i64 iid, void **out) {
    HRESULT hr;
    (void)clsid;
    pnb_com_ensure_factory();
    if (out == NULL) {
        return (pnb_i64)E_POINTER;
    }
    *out = NULL;
    hr = CoCreateInstance(&PNB_CLSID_DEMO, NULL, CLSCTX_INPROC_SERVER, pnb_com_iid_from(iid), out);
    if (FAILED(hr)) {
        *out = NULL;
    }
    return (pnb_i64)hr;
}

pnb_i64 pnb_com_create_progid(const wchar_t *prog_id, void **out) {
    CLSID clsid;
    HRESULT hr;
    if (prog_id == NULL || out == NULL) {
        return (pnb_i64)E_INVALIDARG;
    }
    *out = NULL;
    pnb_com_ensure_init();
    hr = CLSIDFromProgID(prog_id, &clsid);
    if (FAILED(hr)) {
        return (pnb_i64)hr;
    }
    hr = CoCreateInstance(&clsid, NULL, CLSCTX_INPROC_SERVER, &PNB_IID_IDISPATCH, out);
    if (FAILED(hr)) {
        *out = NULL;
    }
    return (pnb_i64)hr;
}

pnb_i64 pnb_com_query_interface(void *obj, pnb_i64 iid, void **out) {
    IUnknown *unk = (IUnknown *)obj;
    HRESULT hr;
    if (unk == NULL || out == NULL) {
        return (pnb_i64)E_INVALIDARG;
    }
    *out = NULL;
    hr = unk->lpVtbl->QueryInterface(unk, pnb_com_iid_from(iid), out);
    if (FAILED(hr)) {
        *out = NULL;
    }
    return (pnb_i64)hr;
}

pnb_i64 pnb_com_refcount(void *obj) {
    IUnknown *unk = (IUnknown *)obj;
    ULONG n;
    if (unk == NULL) {
        return 0;
    }
    n = unk->lpVtbl->AddRef(unk);
    unk->lpVtbl->Release(unk);
    return (pnb_i64)(n ? n - 1 : 0);
}

/* Builds DISPPARAMS from up to four int64 slots (already in call order). */
static HRESULT pnb_com_dispatch(IDispatch *disp, pnb_i64 slot, const VARIANT *args, UINT nargs,
                                VARIANT *result) {
    DISPPARAMS params;
    VARIANT reversed[8];
    UINT i;
    if (disp == NULL) {
        return E_INVALIDARG;
    }
    if (nargs > 8) {
        nargs = 8;
    }
    for (i = 0; i < nargs; i++) {
        reversed[i] = args[nargs - 1 - i];
    }
    params.rgvarg = nargs ? reversed : NULL;
    params.rgdispidNamedArgs = NULL;
    params.cArgs = nargs;
    params.cNamedArgs = 0;
    VariantInit(result);
    return disp->lpVtbl->Invoke(disp, (DISPID)slot, &PNB_IID_NULL, LOCALE_USER_DEFAULT,
                                DISPATCH_METHOD, &params, result, NULL, NULL);
}

pnb_i64 pnb_com_invoke(void *obj, pnb_i64 slot, pnb_i64 arg, pnb_i64 *out) {
    VARIANT in;
    VARIANT result;
    HRESULT hr;
    VariantInit(&in);
    in.vt = VT_I4;
    in.lVal = (LONG)(ULONG)arg;
    hr = pnb_com_dispatch((IDispatch *)obj, slot, &in, 1, &result);
    if (FAILED(hr)) {
        return (pnb_i64)hr;
    }
    if (out != NULL) {
        *out = (pnb_i64)(ULONG)result.lVal;
    }
    VariantClear(&result);
    return 0;
}

pnb_i64 pnb_com_invoke4(void *obj, pnb_i64 slot, pnb_i64 a, pnb_i64 b, pnb_i64 c, pnb_i64 d,
                        pnb_i64 *out) {
    VARIANT in[4];
    VARIANT result;
    HRESULT hr;
    int i;
    for (i = 0; i < 4; i++) {
        VariantInit(&in[i]);
        in[i].vt = VT_I4;
    }
    in[0].lVal = (LONG)(ULONG)a;
    in[1].lVal = (LONG)(ULONG)b;
    in[2].lVal = (LONG)(ULONG)c;
    in[3].lVal = (LONG)(ULONG)d;
    hr = pnb_com_dispatch((IDispatch *)obj, slot, in, 4, &result);
    if (FAILED(hr)) {
        return (pnb_i64)hr;
    }
    if (out != NULL) {
        *out = (pnb_i64)(ULONG)result.lVal;
    }
    VariantClear(&result);
    return 0;
}

pnb_i64 pnb_com_invoke_wstr(void *obj, pnb_i64 slot, const wchar_t *value, wchar_t **out) {
    VARIANT in;
    VARIANT result;
    HRESULT hr;
    VariantInit(&in);
    in.vt = VT_BSTR;
    in.bstrVal = SysAllocString(value != NULL ? value : L"");
    if (in.bstrVal == NULL) {
        return (pnb_i64)E_OUTOFMEMORY;
    }
    hr = pnb_com_dispatch((IDispatch *)obj, slot, &in, 1, &result);
    SysFreeString(in.bstrVal);
    if (FAILED(hr)) {
        return (pnb_i64)hr;
    }
    if (out != NULL) {
        if (result.vt == VT_BSTR && result.bstrVal != NULL) {
            size_t n = wcslen(result.bstrVal);
            wchar_t *copy = (wchar_t *)malloc((n + 1) * sizeof(wchar_t));
            if (copy == NULL) {
                VariantClear(&result);
                return (pnb_i64)E_OUTOFMEMORY;
            }
            memcpy(copy, result.bstrVal, (n + 1) * sizeof(wchar_t));
            *out = copy;
        } else {
            wchar_t *empty = (wchar_t *)malloc(sizeof(wchar_t));
            if (empty != NULL) {
                empty[0] = 0;
            }
            *out = empty;
        }
    }
    VariantClear(&result);
    return 0;
}

pnb_i64 pnb_com_invoke_bool(void *obj, pnb_i64 slot, pnb_i64 value, pnb_i64 *out) {
    VARIANT in;
    VARIANT result;
    HRESULT hr;
    VariantInit(&in);
    in.vt = VT_BOOL;
    in.boolVal = (VARIANT_BOOL)(value != 0 ? -1 : 0);
    hr = pnb_com_dispatch((IDispatch *)obj, slot, &in, 1, &result);
    if (FAILED(hr)) {
        return (pnb_i64)hr;
    }
    if (out != NULL) {
        *out = (result.vt == VT_BOOL && result.boolVal != 0) ? 1 : 0;
    }
    VariantClear(&result);
    return 0;
}
