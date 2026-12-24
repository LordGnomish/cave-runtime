// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors

// Command generate writes the schema that cave-apiserver checks and merges
// objects with, from two sources of one Kubernetes release: the Go types of
// k8s.io/api (names, kinds and optionality of the fields, and the tags of the
// strategic merge patch) and api/openapi-spec/swagger.json of
// kubernetes/kubernetes (required fields, list types and list map keys, enums).
// Both are Apache-2.0, Copyright The Kubernetes Authors.
//
// To renew the file, in an empty directory with this file in it:
//
//	go mod init generate
//	go get k8s.io/api@v0.34.0 k8s.io/apimachinery@v0.34.0
//	curl -LO https://raw.githubusercontent.com/kubernetes/kubernetes/v1.34.0/api/openapi-spec/swagger.json
//	go mod tidy
//	go run . swagger.json > kubernetes-1.34.json
package main

import (
	"encoding/json"
	"fmt"
	"os"
	"reflect"
	"regexp"
	"strconv"
	"strings"

	appsv1 "k8s.io/api/apps/v1"
	authenticationv1 "k8s.io/api/authentication/v1"
	autoscalingv1 "k8s.io/api/autoscaling/v1"
	batchv1 "k8s.io/api/batch/v1"
	coordinationv1 "k8s.io/api/coordination/v1"
	corev1 "k8s.io/api/core/v1"
	discoveryv1 "k8s.io/api/discovery/v1"
	eventsv1 "k8s.io/api/events/v1"
	networkingv1 "k8s.io/api/networking/v1"
	policyv1 "k8s.io/api/policy/v1"
	rbacv1 "k8s.io/api/rbac/v1"
	storagev1 "k8s.io/api/storage/v1"
	"k8s.io/apimachinery/pkg/api/resource"
	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/apimachinery/pkg/runtime"
	"k8s.io/apimachinery/pkg/util/intstr"
)

// Node describes the value of a field, or of an element of a list or a map.
type Node struct {
	// string, bool, int32, int64, float, bytes, quantity, intstr, time,
	// microtime, any, object, list or map.
	Type string `json:"type"`
	// The type of an object, in Types.
	Ref  string `json:"ref,omitempty"`
	Elem *Node  `json:"elem,omitempty"`
	// Left out when it is empty and no pointer (Go: omitempty). A struct is
	// never empty for encoding/json, so there it stands for omitzero.
	OmitEmpty bool `json:"omitEmpty,omitempty"`
	// A pointer: false, 0 and "" are values and stay.
	Pointer       bool     `json:"pointer,omitempty"`
	Required      bool     `json:"required,omitempty"`
	ListType      string   `json:"listType,omitempty"`
	ListKeys      []string `json:"listKeys,omitempty"`
	AtomicMap     bool     `json:"atomicMap,omitempty"`
	PatchStrategy string   `json:"patchStrategy,omitempty"`
	PatchKey      string   `json:"patchKey,omitempty"`
	Enum          []string `json:"enum,omitempty"`
	// What a list key stands for if it is left out.
	Default string `json:"default,omitempty"`
}

// Type is an object with named fields.
type Type struct {
	Atomic bool             `json:"atomic,omitempty"`
	Fields map[string]*Node `json:"fields"`
	// The names of the fields by their numbers in protobuf. A name with a "+"
	// is that of a message in Parts, whose fields belong to this object.
	Proto map[int]string `json:"proto"`
}

var (
	types       = map[string]*Type{}
	parts       = map[string]map[int]string{}
	definitions map[string]map[string]any
	quoted      = regexp.MustCompile("(?m)^ - `\"([^\"]*)\"`")
)

func name(t reflect.Type) string {
	path := t.PkgPath()
	path = strings.ReplaceAll(path, "k8s.io/apimachinery/", "io.k8s.apimachinery.")
	path = strings.ReplaceAll(path, "k8s.io/api/", "io.k8s.api.")
	return strings.ReplaceAll(path, "/", ".") + "." + t.Name()
}

func node(t reflect.Type) *Node {
	if t.Kind() == reflect.Pointer {
		n := node(t.Elem())
		n.Pointer = true
		return n
	}
	switch t {
	case reflect.TypeOf(resource.Quantity{}):
		return &Node{Type: "quantity"}
	case reflect.TypeOf(intstr.IntOrString{}):
		return &Node{Type: "intstr"}
	case reflect.TypeOf(metav1.Time{}):
		return &Node{Type: "time"}
	case reflect.TypeOf(metav1.MicroTime{}):
		return &Node{Type: "microtime"}
	case reflect.TypeOf(metav1.FieldsV1{}), reflect.TypeOf(runtime.RawExtension{}):
		return &Node{Type: "any"}
	}
	switch t.Kind() {
	case reflect.String:
		return &Node{Type: "string"}
	case reflect.Bool:
		return &Node{Type: "bool"}
	case reflect.Int32:
		return &Node{Type: "int32"}
	case reflect.Int64:
		return &Node{Type: "int64"}
	case reflect.Float64:
		return &Node{Type: "float"}
	case reflect.Slice:
		if t.Elem().Kind() == reflect.Uint8 {
			return &Node{Type: "bytes"}
		}
		return &Node{Type: "list", Elem: node(t.Elem())}
	case reflect.Map:
		return &Node{Type: "map", Elem: node(t.Elem())}
	case reflect.Struct:
		add(t)
		return &Node{Type: "object", Ref: name(t)}
	}
	panic(fmt.Sprint("no node for ", t))
}

func add(t reflect.Type) {
	if types[name(t)] != nil {
		return
	}
	definition := definitions[name(t)]
	if definition == nil {
		panic("no definition of " + name(t))
	}
	out := &Type{Fields: map[string]*Node{}}
	out.Atomic = definition["x-kubernetes-map-type"] == "atomic"
	types[name(t)] = out
	fields(t, definition, out)
	out.Proto = numbers(t)
}

// numbers has the names of the fields of a message by their numbers.
func numbers(t reflect.Type) map[int]string {
	out := map[int]string{}
	for i := 0; i < t.NumField(); i++ {
		f := t.Field(i)
		tag := strings.Split(f.Tag.Get("protobuf"), ",")
		if len(tag) < 2 {
			continue
		}
		number, err := strconv.Atoi(tag[1])
		if err != nil {
			panic(err)
		}
		field := strings.Split(f.Tag.Get("json"), ",")[0]
		if field == "" {
			field = "+" + name(f.Type)
			parts[name(f.Type)] = numbers(f.Type)
		}
		out[number] = field
	}
	return out
}

func fields(t reflect.Type, definition map[string]any, out *Type) {
	required := map[string]bool{}
	if list, ok := definition["required"].([]any); ok {
		for _, field := range list {
			required[field.(string)] = true
		}
	}
	properties, _ := definition["properties"].(map[string]any)
	for i := 0; i < t.NumField(); i++ {
		f := t.Field(i)
		tag := strings.Split(f.Tag.Get("json"), ",")
		if f.Anonymous && tag[0] == "" {
			if f.Type != reflect.TypeOf(metav1.TypeMeta{}) {
				fields(f.Type, definition, out)
				continue
			}
			out.Fields["kind"] = &Node{Type: "string", OmitEmpty: true}
			out.Fields["apiVersion"] = &Node{Type: "string", OmitEmpty: true}
			continue
		}
		if tag[0] == "-" || tag[0] == "" {
			continue
		}
		n := node(f.Type)
		for _, option := range tag[1:] {
			if option == "omitzero" || option == "omitempty" && (n.Pointer || f.Type.Kind() != reflect.Struct) {
				n.OmitEmpty = true
			}
		}
		n.Required = required[tag[0]]
		n.PatchStrategy = f.Tag.Get("patchStrategy")
		n.PatchKey = f.Tag.Get("patchMergeKey")
		if p, ok := properties[tag[0]].(map[string]any); ok {
			n.ListType, _ = p["x-kubernetes-list-type"].(string)
			n.AtomicMap = p["x-kubernetes-map-type"] == "atomic"
			if keys, ok := p["x-kubernetes-list-map-keys"].([]any); ok {
				for _, key := range keys {
					n.ListKeys = append(n.ListKeys, key.(string))
				}
			}
			description, _ := p["description"].(string)
			for _, value := range quoted.FindAllStringSubmatch(description, -1) {
				n.Enum = append(n.Enum, value[1])
			}
		} else {
			fmt.Fprintln(os.Stderr, "not in the specification:", t, tag[0])
		}
		if tag[0] == "protocol" && (t.Name() == "ContainerPort" || t.Name() == "ServicePort") {
			n.Default = "TCP" // As in api/openapi-spec/v3; the two that are keys of a list.
		}
		out.Fields[tag[0]] = n
	}
}

func main() {
	file, err := os.ReadFile(os.Args[1])
	if err != nil {
		panic(err)
	}
	var swagger struct {
		Definitions map[string]map[string]any `json:"definitions"`
	}
	if err := json.Unmarshal(file, &swagger); err != nil {
		panic(err)
	}
	definitions = swagger.Definitions
	for _, object := range []any{
		corev1.Pod{}, corev1.Service{}, corev1.ConfigMap{}, corev1.Secret{}, corev1.ServiceAccount{},
		corev1.Event{}, corev1.Endpoints{}, corev1.ResourceQuota{}, corev1.LimitRange{},
		corev1.PersistentVolumeClaim{}, corev1.Namespace{}, corev1.Node{}, corev1.PersistentVolume{},
		corev1.Binding{}, appsv1.Deployment{}, appsv1.StatefulSet{}, appsv1.DaemonSet{},
		appsv1.ReplicaSet{}, batchv1.Job{}, batchv1.CronJob{}, networkingv1.Ingress{},
		networkingv1.NetworkPolicy{}, storagev1.StorageClass{}, rbacv1.Role{}, rbacv1.ClusterRole{},
		rbacv1.RoleBinding{}, rbacv1.ClusterRoleBinding{}, autoscalingv1.Scale{}, policyv1.Eviction{},
		corev1.ReplicationController{}, appsv1.ControllerRevision{}, coordinationv1.Lease{},
		discoveryv1.EndpointSlice{}, eventsv1.Event{}, policyv1.PodDisruptionBudget{}, storagev1.CSINode{},
		authenticationv1.TokenRequest{}, metav1.DeleteOptions{}, metav1.Status{},
	} {
		add(reflect.TypeOf(object))
	}
	encoder := json.NewEncoder(os.Stdout)
	encoder.SetEscapeHTML(false)
	if err := encoder.Encode(map[string]any{
		"source": "kubernetes/kubernetes v1.34.0, Apache-2.0",
		"types":  types,
		"parts":  parts,
	}); err != nil {
		panic(err)
	}
}
